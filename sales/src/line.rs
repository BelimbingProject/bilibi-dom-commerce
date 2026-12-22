//! The unit price of a quotation or sales order line and of a customer price tier.
use crate::prepare::decimal;
use bilibi_agent_api::Result;
use rust_decimal::Decimal;
use serde_json::Value;

/// A unit price as entered, never rounded: it can be finer than the
/// currency (12.50 per 1000 is 0.0125 each), and only the line amounts round to
/// money. Written with the currency's places and no zeros past them.
pub(crate) fn unit_price(v: &Value, places: u32) -> Result<Decimal> {
    let mut price = decimal(v, "unit_price", false)?.normalize();
    price.rescale(price.scale().max(places));
    Ok(price)
}
