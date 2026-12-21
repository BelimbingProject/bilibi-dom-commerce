//! Tenant-defined custom fields (`base/custom_fields`) for quotations and sales orders.
use crate::MODULE;
use bilibi_agent_api::{Error, Result};
use bilibi_custom_fields::{CustomFields, GridSource, RecordType, GRID_SOURCES, RECORD_TYPES};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::{ReadClient, Scope};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub(crate) const QUOTATION_TYPE: &str = "commerce_sales_quotation";
pub(crate) const ORDER_TYPE: &str = "commerce_sales_order";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

inventory::submit! {
    Contribution::new(
        RECORD_TYPES,
        QUOTATION_TYPE,
        provenance!(),
        &RecordType { id: QUOTATION_TYPE, label: "Quotations" },
    )
}
inventory::submit! {
    Contribution::new(
        RECORD_TYPES,
        ORDER_TYPE,
        provenance!(),
        &RecordType { id: ORDER_TYPE, label: "Sales orders" },
    )
}
inventory::submit! {
    Contribution::new(
        GRID_SOURCES,
        QUOTATION_TYPE,
        provenance!(),
        &GridSource {
            record_type: QUOTATION_TYPE,
            table: "commerce_sales_quotations",
            column: "custom_fields",
        },
    )
}
inventory::submit! {
    Contribution::new(
        GRID_SOURCES,
        ORDER_TYPE,
        provenance!(),
        &GridSource {
            record_type: ORDER_TYPE,
            table: "commerce_sales_orders",
            column: "custom_fields",
        },
    )
}

pub(crate) fn record_type(kind: &str) -> Option<&'static str> {
    match kind {
        "quotation" => Some(QUOTATION_TYPE),
        "order" => Some(ORDER_TYPE),
        _ => None,
    }
}

pub(crate) fn name(key: &str) -> String {
    format!("cf_{key}")
}

pub(crate) fn schema() -> Value {
    json!({
        "type": "array",
        "description": "The tenant's custom fields as {key, value} or {key, values} pairs; find the keys, types, pick-lists and record kinds with base.custom_fields.list. A record field's value is the record's ID. An empty or null value clears a field.",
        "items": {
            "type": "object",
            "required": ["key"],
            "properties": {
                "key": {"type": "string", "maxLength": 40},
                "value": {"type": "string", "maxLength": 10000, "nullable": true},
                "values": {"type": "array", "items": {"type": "string", "maxLength": 64}}
            }
        }
    })
}

pub(crate) fn parse_pairs(value: &Value) -> Result<Map<String, Value>> {
    if value.is_null() {
        return Ok(Map::new());
    }
    let pairs = value.as_array().ok_or_else(|| {
        bilibi_agent_api::invalid(
            "custom",
            "Provide a list of {key, value} or {key, values} pairs.",
        )
    })?;
    let mut patch = Map::new();
    for pair in pairs {
        let key = pair["key"]
            .as_str()
            .map(str::trim)
            .filter(|key| !key.is_empty())
            .ok_or_else(|| {
                bilibi_agent_api::invalid("custom", "Each custom field entry needs a key.")
            })?;
        let has_value = pair.get("value").is_some();
        let has_values = pair.get("values").is_some();
        if has_value == has_values {
            return Err(bilibi_agent_api::invalid(
                &name(key),
                "Provide either value or values, not both or neither.",
            ));
        }
        let val = if has_values {
            pair["values"].clone()
        } else {
            pair["value"].clone()
        };
        patch.insert(key.to_owned(), val);
    }
    Ok(patch)
}

pub(crate) fn merge(
    current: &Map<String, Value>,
    stored: &Map<String, Value>,
) -> Map<String, Value> {
    let mut next = current.clone();
    for (key, value) in stored {
        if value.is_null() {
            next.remove(key);
        } else {
            next.insert(key.clone(), value.clone());
        }
    }
    next
}

pub(crate) async fn validate_and_merge(
    fields: &CustomFields,
    sql: &tokio_postgres::Transaction<'_>,
    tx: Option<&MutationTransaction<'_>>,
    scope: &Scope,
    kind: &str,
    patch: &Map<String, Value>,
    current: &Map<String, Value>,
) -> Result<Value> {
    let Some(record_type) = record_type(kind) else {
        if patch.is_empty() {
            return Ok(Value::Object(current.clone()));
        }
        return Err(bilibi_agent_api::invalid(
            "custom",
            "Custom fields are only supported on quotations and sales orders.",
        ));
    };
    let checked = match tx {
        Some(tx) => {
            fields
                .validate_locked(tx.sql(), scope, record_type, patch, current)
                .await?
        }
        None => {
            let client: &dyn ReadClient = sql;
            fields
                .validate(client, scope, record_type, patch, current)
                .await?
        }
    };
    match checked {
        Ok(stored) => Ok(Value::Object(merge(current, &stored))),
        Err(errors) => {
            let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
            for error in errors {
                map.entry(name(&error.field))
                    .or_default()
                    .push(error.message);
            }
            Err(Error::InvalidInput(map))
        }
    }
}

/// Filters stored custom fields down to active keys of `record_type`.
pub(crate) async fn carry_active(
    fields: &CustomFields,
    client: &dyn ReadClient,
    scope: &Scope,
    record_type: &str,
    source_custom: &Value,
) -> bilibi_database::Result<Value> {
    let Some(map) = source_custom.as_object() else {
        return Ok(json!({}));
    };
    if map.is_empty() {
        return Ok(json!({}));
    }
    let active = fields.active(client, scope, record_type).await?;
    let mut out = Map::new();
    for def in active {
        if let Some(val) = map.get(&def.key) {
            out.insert(def.key, val.clone());
        }
    }
    Ok(Value::Object(out))
}

/// Filters a quotation's custom fields down to active keys of the target order record type.
pub(crate) async fn carry_to_order(
    fields: &CustomFields,
    client: &dyn ReadClient,
    scope: &Scope,
    quote_custom: &Value,
) -> bilibi_database::Result<Value> {
    carry_active(fields, client, scope, ORDER_TYPE, quote_custom).await
}
