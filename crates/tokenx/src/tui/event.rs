use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::Result;
use crossterm::event::{self, KeyEvent, KeyEventKind, MouseEvent, MouseEventKind};

pub enum Event {
    Key(KeyEvent),
    Mouse(MouseEvent),
    Resize(u16, u16),
    BackgroundReady,
    InputError(io::Error),
}

pub struct EventHandler {
    rx: mpsc::Receiver<Event>,
    tx: mpsc::Sender<Event>,
    stopped: Arc<AtomicBool>,
    tick_rate: Duration,
    next_tick: Instant,
}

fn should_forward_key_event(key: &KeyEvent) -> bool {
    matches!(key.kind, KeyEventKind::Press | KeyEventKind::Repeat)
}

fn read_terminal_event(
    tick_rate: Duration,
    poll: impl FnOnce(Duration) -> io::Result<bool>,
    read: impl FnOnce() -> io::Result<event::Event>,
) -> io::Result<Option<Event>> {
    if !poll(tick_rate)? {
        return Ok(None);
    }
    Ok(match read()? {
        event::Event::Key(key) if should_forward_key_event(&key) => Some(Event::Key(key)),
        event::Event::Mouse(mouse)
            if matches!(mouse.kind, MouseEventKind::Moved | MouseEventKind::Drag(_)) =>
        {
            None
        }
        event::Event::Mouse(mouse) => Some(Event::Mouse(mouse)),
        event::Event::Resize(width, height) => Some(Event::Resize(width, height)),
        _ => None,
    })
}

impl EventHandler {
    pub fn new(tick_rate: Duration) -> Self {
        let handler = Self::channel(tick_rate);
        let event_tx = handler.sender();
        let stopped = Arc::clone(&handler.stopped);

        thread::spawn(move || {
            while !stopped.load(Ordering::Relaxed) {
                match read_terminal_event(tick_rate, event::poll, event::read) {
                    Ok(Some(event)) => {
                        if event_tx.send(event).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        let _ = event_tx.send(Event::InputError(error));
                        break;
                    }
                }
            }
        });

        handler
    }

    fn channel(tick_rate: Duration) -> Self {
        let (tx, rx) = mpsc::channel();
        Self {
            rx,
            tx,
            stopped: Arc::default(),
            tick_rate,
            next_tick: Instant::now() + tick_rate,
        }
    }

    pub(super) fn sender(&self) -> mpsc::Sender<Event> {
        self.tx.clone()
    }

    pub fn next(&mut self) -> Result<(Option<Event>, bool)> {
        self.next_with_clock(Instant::now)
    }

    // A slow frame can miss many deadlines. Deliver at most one tick alongside
    // ready input, without delaying input or replaying missed redraws.
    fn next_with_clock(&mut self, now: impl Fn() -> Instant) -> Result<(Option<Event>, bool)> {
        let wait = self.next_tick.saturating_duration_since(now());
        let event = match self.rx.recv_timeout(wait) {
            Ok(event) => Some(event),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
            Err(error) => return Err(error.into()),
        };
        let now = now();
        let due = now >= self.next_tick;
        if due {
            self.next_tick = now + self.tick_rate;
        }
        Ok((event, due))
    }
}

impl Drop for EventHandler {
    fn drop(&mut self) {
        // An idle reader no longer sends ticks to detect a closed receiver.
        self.stopped.store(true, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyEventState, KeyModifiers};

    fn key(kind: KeyEventKind) -> KeyEvent {
        KeyEvent {
            code: KeyCode::Tab,
            modifiers: KeyModifiers::NONE,
            kind,
            state: KeyEventState::NONE,
        }
    }

    #[test]
    fn forwards_press_and_repeat_but_not_release() {
        assert!(should_forward_key_event(&key(KeyEventKind::Press)));
        assert!(should_forward_key_event(&key(KeyEventKind::Repeat)));
        assert!(!should_forward_key_event(&key(KeyEventKind::Release)));
    }

    #[test]
    fn poll_failure_is_returned_without_reading_or_emitting_a_tick() {
        let result = read_terminal_event(
            Duration::ZERO,
            |_| {
                Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "poll failed",
                ))
            },
            || panic!("read must not follow failed polling"),
        );
        let error = result
            .err()
            .expect("poll failure must reach the event owner");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(error.to_string(), "poll failed");
    }

    #[test]
    fn read_failure_is_returned_instead_of_an_ignored_event_tick() {
        let result = read_terminal_event(
            Duration::ZERO,
            |_| Ok(true),
            || Err(io::Error::new(io::ErrorKind::BrokenPipe, "read failed")),
        );
        let error = result
            .err()
            .expect("read failure must reach the event owner");
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(error.to_string(), "read failed");
    }

    #[test]
    fn idle_polls_focus_and_pointer_motion_do_not_queue_redraws() {
        assert!(matches!(
            read_terminal_event(
                Duration::ZERO,
                |_| Ok(false),
                || panic!("idle poll must not read")
            ),
            Ok(None)
        ));
        let mut mouse = MouseEvent {
            kind: MouseEventKind::Moved,
            column: 5,
            row: 10,
            modifiers: KeyModifiers::NONE,
        };
        for event in [
            event::Event::FocusGained,
            event::Event::FocusLost,
            event::Event::Mouse(mouse),
        ] {
            assert!(matches!(
                read_terminal_event(Duration::ZERO, |_| Ok(true), || Ok(event)),
                Ok(None)
            ));
        }
        let left = event::MouseButton::Left;
        mouse.kind = MouseEventKind::Drag(left);
        assert!(matches!(
            read_terminal_event(
                Duration::ZERO,
                |_| Ok(true),
                || Ok(event::Event::Mouse(mouse))
            ),
            Ok(None)
        ));
        for kind in [MouseEventKind::ScrollUp, MouseEventKind::Down(left)] {
            mouse.kind = kind;
            assert!(matches!(
                read_terminal_event(Duration::ZERO, |_| Ok(true), || Ok(event::Event::Mouse(mouse))),
                Ok(Some(Event::Mouse(actual))) if actual == mouse
            ));
        }
    }

    #[test]
    fn overdue_frame_handles_input_and_one_tick_without_delaying_background_work() {
        let mut handler = EventHandler::channel(Duration::from_millis(100));
        let resumed = handler.next_tick + Duration::from_secs(7200);
        let refresh = KeyEvent::new(KeyCode::Char('r'), KeyModifiers::NONE);
        let tx = handler.sender();
        tx.send(Event::Key(refresh)).unwrap();
        tx.send(Event::BackgroundReady).unwrap();
        assert!(matches!(handler.next_with_clock(|| resumed).unwrap(),
            (Some(Event::Key(key)), true) if key == refresh));
        assert!(matches!(
            handler.next_with_clock(|| resumed).unwrap(),
            (Some(Event::BackgroundReady), false)
        ));
        let deadline = resumed + handler.tick_rate;
        assert_eq!(handler.next_tick, deadline);
        assert!(matches!(
            handler.next_with_clock(|| deadline).unwrap(),
            (None, true)
        ));
    }
}
