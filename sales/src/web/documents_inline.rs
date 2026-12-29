//! Inline detail-page editing helpers for header fields, shipping metadata, and custom fields.
use super::{contract_error_message, custom_ui, documents::DocState, render};
use crate::{contributions::PAGES, custom, prepare::text};
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{CommitOutcome, CommitStatus, Form, Html, RecordPicker, StatusKind};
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
        let mut remount_grid = false;
        if field == "currency_code" {
            let changed = !submitted
                .trim()
                .eq_ignore_ascii_case(text(&record.facts, "currency_code"));
            if changed {
                if let Some(lines) = self.reprice_header_lines(db, scope, &record, true).await? {
                    input["lines"] = json!(lines);
                }
                remount_grid = true;
            } else {
                input["lines"] = record.facts["lines"].clone();
            }
        } else if field == "price_on" && submitted.trim() != text(&record.facts, "price_on") {
            if let Some(lines) = self.reprice_header_lines(db, scope, &record, false).await? {
                input["lines"] = json!(lines);
                remount_grid = true;
            }
        }
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        };
        let status = match self.contracts.submit(db, &call, input).await {
            Ok(_) => {
                if remount_grid {
                    self.grid_generation += 1;
                }
                CommitStatus::Saved
            }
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

    pub(super) async fn save_quotation_contact(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        picked: Option<&str>,
    ) -> Result<()> {
        let Some(record) = self.record.clone() else {
            return Ok(());
        };
        let (event, contact_val) = match picked {
            Some(raw) => {
                let id = raw
                    .strip_prefix("person:")
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                    .ok_or(Error::Invalid)?;
                ("pick_quotation_contact", json!(id))
            }
            None => ("clear_quotation_contact", Value::Null),
        };
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract: "commerce.sales.quotation.update",
        };
        let input = json!({
            "company_id": record.company_id,
            "id": record.id,
            "revision": record.revision,
            "contact_id": contact_val,
        });
        let status = match self.contracts.submit(db, &call, input).await {
            Ok(_) => {
                self.contact_query.clear();
                CommitStatus::Saved
            }
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                let reasons: Vec<&str> = fields.values().flatten().map(String::as_str).collect();
                CommitStatus::refusal("contact", picked.unwrap_or_default(), &reasons)
            }
            Err(e) => CommitStatus::Error(contract_error_message(&e)),
        };
        self.statuses.put("contact_id", status);
        Ok(())
    }

    pub(super) async fn contact_picker_load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        self.contact_picker = Html::EMPTY;
        if !self.editing || self.kind != "quotation" || self.writing_company(scope).is_none() {
            return Ok(());
        }
        let query = self.form.get("contact_search").cloned().unwrap_or_default();
        let chosen = self.form.get("contact").cloned();
        let mut selected = None;
        if let Some(value) = chosen.as_deref() {
            if let Some(id) = value
                .strip_prefix("person:")
                .and_then(|id| id.parse::<i64>().ok())
                .filter(|id| *id > 0)
            {
                let resolved = self
                    .records
                    .resolve(
                        db,
                        scope,
                        &[bilibi_records::Reference::new("person", id.to_string())],
                    )
                    .await?;
                if let Some(record) = resolved.first() {
                    selected = Some((value, record.pill("quotation-contact-chosen", self.framed)));
                }
            }
        }
        let mut hits = if selected.is_none() && !query.is_empty() {
            self.records.search(db, scope, &["person"], &query).await?
        } else {
            vec![]
        };
        if !hits.is_empty() && self.form.get("customer_kind").map(String::as_str) == Some("company")
        {
            if let Some(code) = self
                .form
                .get("customer_code")
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
            {
                let client = db.get().await?;
                if let Some(org_id) = self
                    .parties
                    .parties_by_codes(&**client, scope, &[code.to_owned()])
                    .await?
                    .into_iter()
                    .find(|i| i.record_kind() == "company")
                    .map(|i| i.record_id())
                {
                    let ids: Vec<i64> = hits.iter().filter_map(|h| h.id.parse().ok()).collect();
                    let allowed = crate::catalog::affiliated_person_ids(
                        &**client,
                        scope.tenant(),
                        org_id,
                        &ids,
                    )
                    .await?;
                    hits.retain(|h| h.id.parse::<i64>().is_ok_and(|id| allowed.contains(&id)));
                }
            }
        }
        let errors = self.errors.get("contact_id").cloned().unwrap_or_default();
        self.contact_picker = render(
            &RecordPicker::new(
                "quotation-contact",
                "form",
                "contact",
                "Contact (optional)",
                &query,
                &self.records.picker_hits(&hits),
                selected,
                ("pick_contact", "clear_contact"),
                errors,
            )
            .hint("For a company customer, choose a contact affiliated with that company."),
        )?;
        Ok(())
    }

    pub(super) async fn contact_detail_load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        self.contact_detail_html = Html::EMPTY;
        let Some(record) = &self.record else {
            return Ok(());
        };
        if self.kind != "quotation" {
            return Ok(());
        }
        let contact_id = record.facts["contact_id"].as_i64().filter(|id| *id > 0);
        let pill = if let Some(id) = contact_id {
            let resolved = self
                .records
                .resolve(
                    db,
                    scope,
                    &[bilibi_records::Reference::new("person", id.to_string())],
                )
                .await?;
            resolved
                .into_iter()
                .next()
                .map(|r| r.pill("doc-contact-chosen", self.framed))
        } else {
            None
        };
        let editable = self.manage && record.status == "draft";
        self.contact_detail_html = if editable {
            let query = self.contact_query.clone();
            let hits = if pill.is_none() && !query.is_empty() {
                let mut found = self.records.search(db, scope, &["person"], &query).await?;
                if text(&record.facts, "customer_kind") == "company" {
                    if let Some(org_id) = record.facts["customer_id"].as_i64().filter(|id| *id > 0)
                    {
                        let client = db.get().await?;
                        let ids: Vec<i64> =
                            found.iter().filter_map(|h| h.id.parse().ok()).collect();
                        let allowed = crate::catalog::affiliated_person_ids(
                            &**client,
                            scope.tenant(),
                            org_id,
                            &ids,
                        )
                        .await?;
                        found.retain(|h| h.id.parse::<i64>().is_ok_and(|id| allowed.contains(&id)));
                    }
                }
                self.records.picker_hits(&found)
            } else {
                Vec::new()
            };
            let errors = match self.statuses.get("contact_id") {
                CommitStatus::Error(msg) => vec![msg],
                _ => Vec::new(),
            };
            let selected_owned = contact_id
                .zip(pill)
                .map(|(id, p)| (format!("person:{id}"), p));
            let mut picker = RecordPicker::new(
                "doc-contact",
                "contact_ref",
                "contact",
                "Contact",
                &query,
                &hits,
                selected_owned
                    .as_ref()
                    .map(|(v, p)| (v.as_str(), p.clone())),
                ("pick_quotation_contact", "clear_quotation_contact"),
                errors,
            )
            .in_fact()
            .search_name("contact_ref[contact_search]");
            if text(&record.facts, "customer_kind") == "company" {
                picker = picker.hint("Choose a contact affiliated with the customer company.");
            }
            let mut out = render(&Form {
                id: "doc-contact-form",
                event: "contact_search",
                change: true,
                body: render(&picker)?,
                ..Form::default()
            })?;
            out.push(&render(&CommitOutcome::saved(
                "doc-contact-status",
                self.statuses.get("contact_id"),
            ))?);
            out
        } else if let Some(p) = pill {
            render(&p)?
        } else {
            let name = text(&record.facts, "contact_name");
            let code = text(&record.facts, "contact_code");
            if !name.is_empty() {
                Html::text(name)
            } else if !code.is_empty() {
                Html::text(code)
            } else {
                Html::text("—")
            }
        };
        Ok(())
    }

    pub(super) async fn resolve_product_defaults(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        product_id: i64,
        customer_kind: &str,
        customer_code: &str,
        currency: &str,
        price_on: &str,
        quantity: rust_decimal::Decimal,
    ) -> Result<(String, String, Option<String>)> {
        let client = db.get().await?;
        let product = self.products.get(&**client, scope, product_id).await?;
        let customer_id = if !customer_kind.is_empty() && !customer_code.is_empty() {
            self.parties
                .parties_by_codes(&**client, scope, &[customer_code.to_owned()])
                .await?
                .into_iter()
                .find(|i| i.record_kind() == customer_kind)
                .map(|i| i.record_id())
        } else {
            None
        };
        let effective_price_on = if price_on.trim().is_empty() {
            crate::prepare::today(&**client, scope, company).await?
        } else {
            price_on.trim().to_owned()
        };
        let price =
            if !currency.is_empty() && effective_price_on.parse::<jiff::civil::Date>().is_ok() {
                crate::catalog::resolve_unit_price(
                    &**client,
                    scope,
                    company,
                    (!customer_kind.is_empty()).then_some(customer_kind),
                    customer_id,
                    product_id,
                    currency,
                    quantity,
                    &effective_price_on,
                    &self.products,
                )
                .await
                .map_err(|_| Error::Internal)?
            } else {
                None
            };
        Ok((
            product.name,
            product.base_unit,
            price.map(|p| {
                let mut price = p.normalize();
                price.rescale(price.scale().max(2));
                price.to_string()
            }),
        ))
    }

    pub(super) async fn copy_document(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &str,
    ) -> Result<()> {
        let (expected_kind, contract, success_msg) = match event {
            "order_from_quotation" => (
                "quotation",
                "commerce.sales.order.create",
                "Draft sales order created.",
            ),
            "duplicate_quotation" => (
                "quotation",
                "commerce.sales.quotation.duplicate",
                "Quotation duplicated.",
            ),
            "copy_order_to_quotation" => (
                "order",
                "commerce.sales.order.copy_to_quotation",
                "Draft quotation created from sales order.",
            ),
            _ => return Ok(()),
        };
        if self.kind != expected_kind {
            return Ok(());
        }
        let Some(record) = self.record.clone().filter(|r| r.company_id > 0) else {
            return Ok(());
        };
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        };
        let (target, input) = if event == "order_from_quotation" {
            (
                "order",
                json!({"company_id": record.company_id, "quotation_id": record.id}),
            )
        } else {
            (
                "quotation",
                json!({"company_id": record.company_id, "id": record.id}),
            )
        };
        match self.contracts.submit(db, &call, input).await {
            Ok(out) => {
                if let Some(id) = out["id"].as_i64().or_else(|| out["result"]["id"].as_i64()) {
                    self.redirect = Some(format!("{}/{id}", super::path_for_kind(target)));
                }
                self.flash = Some((StatusKind::Success, success_msg.into()));
            }
            Err(e) => {
                self.flash = Some((StatusKind::Error, contract_error_message(&e)));
            }
        }
        Ok(())
    }
}
