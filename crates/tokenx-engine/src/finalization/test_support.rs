#![cfg(test)]

use super::{price_source_eligible_messages, retain_source_eligible_messages, RecordPricing};
use crate::{input_health, pricing, records, ModelMappings};

pub(crate) fn finalize_message_identities<M: AsMut<records::UsageRecord>>(messages: &mut Vec<M>) {
    let _ = retain_source_eligible_messages(messages);
    let _ = price_source_eligible_messages(
        messages,
        RecordPricing::all(None),
        &ModelMappings::default(),
    );
}

pub(crate) fn finalize_token_priced_messages<M: AsMut<records::UsageRecord>>(
    messages: &mut Vec<M>,
    pricing: Option<&pricing::PricingService>,
) -> input_health::RejectionSummary {
    let mut rejections = retain_source_eligible_messages(messages);
    rejections.merge(&price_source_eligible_messages(
        messages,
        RecordPricing::all(pricing),
        &ModelMappings::default(),
    ));
    rejections
}

#[test]
fn pricing_window_uses_local_dates_and_checks_nonstandard_rates() {
    let date = jiff::civil::Date::new(2026, 7, 2).unwrap();
    let dates = crate::DateRange::bounded(Some(date), Some(date)).unwrap();
    let calendar = crate::CalendarContext::explicit("America/Los_Angeles").unwrap();
    let midnight = "2026-07-02T07:00:00Z"
        .parse::<jiff::Timestamp>()
        .unwrap()
        .as_millisecond();
    let interval = |row| {
        let service = pricing::PricingService::new(
            std::collections::HashMap::from([("model".to_owned(), row)]),
            Default::default(),
        );
        let pricing = RecordPricing::new(Some(&service), &dates, &calendar);
        assert!(pricing.for_timestamp(midnight).is_some());
        pricing.for_timestamp(midnight - 1).is_some()
    };
    let mut row = pricing::ModelPricing {
        input_cost_per_token: Some(0.001),
        ..Default::default()
    };
    assert!(!interval(row.clone()));
    row.service_tiers.input_cost_per_token_priority = Some(f64::MAX);
    assert!(interval(row.clone()));
    row.service_tiers.input_cost_per_token_priority = None;
    row.time_period_prices = Some(vec![pricing::TimePeriodPrice {
        output_cost_per_token: Some(f64::MAX),
        ..Default::default()
    }]);
    assert!(interval(row));
}
