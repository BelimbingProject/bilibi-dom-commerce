//! The unit price of a quotation or sales order line, and errors that name their line.
use crate::prepare::decimal;
use bilibi_agent_api::Result;
use rust_decimal::Decimal;
use serde_json::Value;

/// Names the line a field error is about, so a form can mark that field.
pub(crate) fn refused(index: usize, error: bilibi_agent_api::Error) -> bilibi_agent_api::Error {
    match error {
        bilibi_agent_api::Error::InvalidInput(fields) => bilibi_agent_api::Error::InvalidInput(
            fields
                .into_iter()
                .map(|(field, messages)| (format!("lines.{index}.{field}"), messages))
                .collect(),
        ),
        other => other,
    }
}

/// A line's unit price as entered, never rounded: it can be finer than the
/// currency (12.50 per 1000 is 0.0125 each), and only the line amounts round to
/// money. Written with the currency's places and no zeros past them.
pub(crate) fn unit_price(v: &Value, places: u32) -> Result<Decimal> {
    let mut price = decimal(v, "unit_price", false)?.normalize();
    price.rescale(price.scale().max(places));
    Ok(price)
}
