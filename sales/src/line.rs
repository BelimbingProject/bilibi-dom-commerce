//! Unit price parsing and shared line rounding (ADR 48) for tax-exclusive and
//! tax-inclusive quotation, sales order and return lines.
use crate::prepare::decimal;
use bilibi_agent_api::Result;
use bilibi_currency::Places;
use rust_decimal::Decimal;
use serde_json::Value;

/// A unit price as entered, never rounded: it can be finer than the
/// currency (12.50 per 1000 is 0.0125 each), and only the line amounts round to
/// money. Written with the currency's places and no zeros past them.
pub(crate) fn unit_price(v: &Value, places: u32) -> Result<Decimal> {
    let mut price = decimal(v, "unit_price", false)?.normalize();
    // money-rounding: unit prices keep up to 4 entered decimals and display at least currency places.
    price.rescale(price.scale().max(places));
    Ok(price)
}

/// Work out `(subtotal, tax_total)` for one line through `bilibi_currency::Places`.
/// When `price_includes_tax` is true, `subtotal + tax_total` equals the rounded
/// shelf line total (`quantity * unit_price`).
pub(crate) fn amounts(
    places: Places,
    quantity: Decimal,
    price: Decimal,
    rate: Decimal,
    price_includes_tax: bool,
) -> Result<(Decimal, Decimal)> {
    if price_includes_tax {
        let gross = places
            .line(quantity, price)
            .ok_or_else(|| bilibi_agent_api::invalid("lines", "The line amount is too large."))?;
        places
            .tax_inclusive(gross, rate)
            .ok_or_else(|| bilibi_agent_api::invalid("lines", "The line tax is too large."))
    } else {
        let net = places
            .line(quantity, price)
            .ok_or_else(|| bilibi_agent_api::invalid("lines", "The line amount is too large."))?;
        let tax = places
            .tax(net, rate)
            .ok_or_else(|| bilibi_agent_api::invalid("lines", "The line tax is too large."))?;
        Ok((net, tax))
    }
}
