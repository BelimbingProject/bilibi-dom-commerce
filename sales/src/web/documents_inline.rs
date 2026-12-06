//! Inline detail-page editing helpers for header fields, shipping metadata, and custom fields.
use super::{contract_error_message, custom_ui, documents::DocState};
use crate::{contributions::PAGES, custom, prepare::text, Record};
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::CommitStatus;
use serde_json::{json, Value};

impl DocState {
    pub(super) async fn save_inline_header(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        let Some(record) = self.record.clone() else {
            return Ok(());
        };
        let field = text(v, "field").to_owned();
        let submitted = v["value"].as_str().ok_or(Error::Invalid)?;
        let rev = v["version"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(record.revision);
        let event = if self.kind == "quotation" {
            "save_quotation_field"
        } else {
            "save_order_field"
        };
        let contract = if self.kind == "quotation" {
            "commerce.sales.quotation.update"
        } else {
            "commerce.sales.order.update"
        };
        let mut input = json!({
            "company_id": record.company_id,
            "id": record.id,
            "revision": rev,
        });
        if submitted.trim().is_empty()
            && matches!(
                field.as_str(),
                "reference" | "incoterm_code" | "payment_term_code"
            )
        {
            input[&field] = Value::Null;
        } else {
            input[&field] = json!(submitted);
        }
        if field == "currency_code" {
            input["lines"] = record.facts["lines"].clone();
        }
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        };
        let status = match self.contracts.submit(db, &call, input).await {
            Ok(_) => CommitStatus::Saved,
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                let reasons: Vec<&str> = fields.values().flatten().map(String::as_str).collect();
                CommitStatus::refusal(&field.replace('_', " "), submitted, &reasons)
            }
            Err(e) => CommitStatus::Error(contract_error_message(&e)),
        };
        self.statuses.put(field, status);
        Ok(())
    }

    pub(super) async fn save_inline_shipping(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        let Some(record) = self.record.clone() else {
            return Ok(());
        };
        let field = text(v, "field").to_owned();
        let submitted = v["value"].as_str().ok_or(Error::Invalid)?;
        let rev = v["version"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(record.revision);
        let mut input = json!({
            "company_id": record.company_id,
            "id": record.id,
            "revision": rev,
        });
        if submitted.trim().is_empty() {
            input[&field] = Value::Null;
        } else if field == "container_count" {
            if let Ok(n) = submitted.trim().parse::<i64>() {
                input[&field] = json!(n);
            } else {
                input[&field] = json!(0);
            }
        } else {
            input[&field] = json!(submitted);
        }
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event: "save_shipping_field",
            contract: "commerce.sales.order.update_shipping",
        };
        let status = match self.contracts.submit(db, &call, input).await {
            Ok(_) => CommitStatus::Saved,
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                let reasons: Vec<&str> = fields.values().flatten().map(String::as_str).collect();
                CommitStatus::refusal(&field.replace('_', " "), submitted, &reasons)
            }
            Err(e) => CommitStatus::Error(contract_error_message(&e)),
        };
        self.statuses.put(format!("ship_{field}"), status);
        Ok(())
    }

    pub(super) async fn save_inline_custom(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        let Some(record) = self.record.clone() else {
            return Ok(());
        };
        let field = v["field"].as_str().ok_or(Error::Invalid)?;
        let submitted = v["value"].as_str().ok_or(Error::Invalid)?;
        let rev = v["version"]
            .as_str()
            .and_then(|s| s.parse::<i64>().ok())
            .unwrap_or(record.revision);
        let (label, pair) = custom_ui::check_pair_from_inline(&self.custom_defs, field, submitted)?;
        let (event, contract) = if self.kind == "quotation" {
            ("save_quotation_custom", "commerce.sales.quotation.update")
        } else {
            ("save_order_custom", "commerce.sales.order.update")
        };
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        };
        let input = json!({
            "company_id": record.company_id,
            "id": record.id,
            "revision": rev,
            "custom": [pair],
        });
        let status = match self.contracts.submit(db, &call, input).await {
            Ok(_) => CommitStatus::Saved,
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                let reasons: Vec<&str> = fields.values().flatten().map(String::as_str).collect();
                CommitStatus::refusal(&label, submitted, &reasons)
            }
            Err(e) => CommitStatus::Error(contract_error_message(&e)),
        };
        self.statuses.put(field, status);
        Ok(())
    }

    pub(super) async fn save_custom_reference(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        key: &str,
        picked: Option<&str>,
    ) -> Result<()> {
        let Some(record) = self.record.clone() else {
            return Ok(());
        };
        let Some(def) = self.custom_defs.iter().find(|d| d.key == key).cloned() else {
            return Ok(());
        };
        let name = custom::name(key);
        let val = match picked {
            Some(r) => json!(bilibi_custom_fields::picked(&def, r).ok_or(Error::Invalid)?),
            None => Value::Null,
        };
        let (event, contract) = if self.kind == "quotation" {
            if picked.is_some() {
                (
                    "pick_quotation_custom_ref",
                    "commerce.sales.quotation.update",
                )
            } else {
                (
                    "clear_quotation_custom_ref",
                    "commerce.sales.quotation.update",
                )
            }
        } else if picked.is_some() {
            ("pick_order_custom_ref", "commerce.sales.order.update")
        } else {
            ("clear_order_custom_ref", "commerce.sales.order.update")
        };
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        };
        let input = json!({
            "company_id": record.company_id,
            "id": record.id,
            "revision": record.revision,
            "custom": [{"key": def.key, "value": val}],
        });
        let status = match self.contracts.submit(db, &call, input).await {
            Ok(_) => {
                self.custom_ref_queries.remove(&name);
                CommitStatus::Saved
            }
            Err(e) => CommitStatus::Error(contract_error_message(&e)),
        };
        self.statuses.put(name, status);
        Ok(())
    }

    pub(super) fn read_draft_lines_array(record: &Record) -> Vec<Value> {
        record.facts["lines"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .map(|l| {
                json!({
                    "product_id": l["product_id"],
                    "description": l["description"],
                    "quantity": l["quantity"],
                    "unit": l["unit"],
                    "unit_price": l["unit_price"],
                    "tax_code": l["tax_code"],
                    "tax_rate": l["tax_rate"],
                })
            })
            .collect()
    }
}
