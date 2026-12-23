//! Order shipping container/vessel metadata and delivery completion checks.
use crate::{prepare::text, Record};
use bilibi_agent_api::{OperationClient, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Map, Value};
use std::str::FromStr;

pub(crate) const TEXT_FIELDS: [(&str, &str, usize); 5] = [
    ("container_type", "Container type", 80),
    ("vessel_voyage", "Vessel / voyage", 200),
    ("seal_number", "Seal number", 120),
    ("port_of_loading", "Port of loading", 160),
    ("port_of_discharge", "Port of discharge", 160),
];

pub(crate) fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "container_type": {"type": "string", "maxLength": 80, "nullable": true},
            "container_count": {"type": "integer", "minimum": 1, "maximum": 10000, "nullable": true},
            "vessel_voyage": {"type": "string", "maxLength": 200, "nullable": true},
            "seal_number": {"type": "string", "maxLength": 120, "nullable": true},
            "port_of_loading": {"type": "string", "maxLength": 160, "nullable": true},
            "port_of_discharge": {"type": "string", "maxLength": 160, "nullable": true},
            "etd": {"type": "string", "maxLength": 10, "nullable": true},
            "eta": {"type": "string", "maxLength": 10, "nullable": true}
        }
    })
}

fn check_text(v: &Value, key: &str, max: usize, out: &mut Map<String, Value>) -> Result<()> {
    let Some(raw) = v.get(key) else {
        return Ok(());
    };
    if raw.is_null() {
        out.remove(key);
        return Ok(());
    }
    let Some(s) = raw.as_str() else {
        return Err(bilibi_agent_api::invalid(key, "Enter text."));
    };
    let s = s.trim();
    if s.is_empty() {
        out.remove(key);
        return Ok(());
    }
    if s.chars().count() > max {
        return Err(bilibi_agent_api::invalid(
            key,
            format!("Use up to {max} characters."),
        ));
    }
    if s.contains('\0') {
        return Err(bilibi_agent_api::invalid(
            key,
            "Remove unsupported characters.",
        ));
    }
    out.insert(key.to_owned(), json!(s));
    Ok(())
}

fn check_date(v: &Value, key: &str, out: &mut Map<String, Value>) -> Result<()> {
    let Some(raw) = v.get(key) else {
        return Ok(());
    };
    if raw.is_null() {
        out.remove(key);
        return Ok(());
    }
    let Some(s) = raw.as_str() else {
        return Err(bilibi_agent_api::invalid(
            key,
            "Enter a date as YYYY-MM-DD.",
        ));
    };
    let s = s.trim();
    if s.is_empty() {
        out.remove(key);
        return Ok(());
    }
    if s.len() != 10 || jiff::civil::Date::from_str(s).is_err() {
        return Err(bilibi_agent_api::invalid(
            key,
            "Enter a date as YYYY-MM-DD.",
        ));
    }
    out.insert(key.to_owned(), json!(s));
    Ok(())
}

/// Merges `patch` into `current` shipping metadata, validating every supplied field.
/// Omitted keys keep their current value; `null` or empty string clears a field.
pub(crate) fn merge(current: &Value, patch: &Value) -> Result<Value> {
    let mut out = current.as_object().cloned().unwrap_or_default();
    if patch.is_null() {
        return Ok(Value::Object(out));
    }
    if !patch.is_object() {
        return Err(bilibi_agent_api::invalid(
            "shipping",
            "Shipping details must be an object.",
        ));
    }
    for (key, _, max) in TEXT_FIELDS {
        check_text(patch, key, max, &mut out)?;
    }
    if let Some(raw) = patch.get("container_count") {
        if raw.is_null() || raw.as_str().is_some_and(|s| s.trim().is_empty()) {
            out.remove("container_count");
        } else {
            let count = raw
                .as_i64()
                .or_else(|| raw.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                .filter(|n| (1..=10_000).contains(n))
                .ok_or_else(|| {
                    bilibi_agent_api::invalid(
                        "container_count",
                        "Enter a container count between 1 and 10,000.",
                    )
                })?;
            out.insert("container_count".to_owned(), json!(count));
        }
    }
    check_date(patch, "etd", &mut out)?;
    check_date(patch, "eta", &mut out)?;
    if let (Some(etd), Some(eta)) = (
        out.get("etd").and_then(Value::as_str),
        out.get("eta").and_then(Value::as_str),
    ) {
        if eta < etd {
            return Err(bilibi_agent_api::invalid(
                "eta",
                "ETA must be on or after ETD.",
            ));
        }
    }
    Ok(Value::Object(out))
}

pub(crate) fn check_editable_status(status: &str) -> Result<()> {
    match status {
        "draft" | "confirmed" => Ok(()),
        "finished" => Err(bilibi_agent_api::invalid(
            "status",
            "Shipping details cannot be updated on a finished sales order.",
        )),
        _ => Err(bilibi_agent_api::invalid(
            "status",
            "Shipping details cannot be updated on a cancelled sales order.",
        )),
    }
}

/// True when every line on the sales order has delivered quantity >= ordered quantity.
pub(crate) async fn is_fully_delivered(
    c: &dyn OperationClient,
    s: &Scope,
    co: i64,
    order: &Record,
) -> Result<bool> {
    let Some(lines) = order.facts["lines"].as_array() else {
        return Ok(false);
    };
    if lines.is_empty() {
        return Ok(false);
    }
    let used = crate::delivery::quantities(c, s, co, order.id).await?;
    for line in lines {
        let Some(number) = line["line_number"].as_i64() else {
            return Err(bilibi_database::Error::Internal.into());
        };
        let ordered = Decimal::from_str(text(line, "quantity"))
            .map_err(|_| bilibi_database::Error::Internal)?;
        let delivered = used.get(&number).copied().unwrap_or_default().delivered;
        if delivered < ordered {
            return Ok(false);
        }
    }
    Ok(true)
}
