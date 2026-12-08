//! Customer and product pickers, and the product facts a choice fills in.
use super::{documents::DocState, render};
use crate::{contributions::PAGES, prepare::text};
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_principal_directory::{PrincipalKind, PrincipalRef, Query};
use bilibi_records::Reference;
use bilibi_tenancy::Scope;
use bilibi_ui::{Form, RecordPicker};
use rust_decimal::Decimal;
use serde_json::json;
use std::str::FromStr;

const NO_PRICE: &str =
    "No default price found. Choose currency and pricing date or enter a unit price.";

impl DocState {
    pub(super) async fn prefill_currency(
        &mut self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
    ) -> Result<()> {
        if !self.editing || !matches!(self.kind, "quotation" | "order") {
            return Ok(());
        }
        if self.form.contains_key("currency_code") {
            return Ok(());
        }
        let Some(company) = self.writing_company(scope) else {
            return Ok(());
        };
        let Ok(company) = OrganisationId::new(company) else {
            return Ok(());
        };
        if let Some(currency) = self.currencies.base(client, scope, Some(company)).await? {
            self.form.insert("currency_code".into(), currency.code);
        }
        Ok(())
    }

    pub(super) async fn customer_surface(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        self.customer_picker = bilibi_ui::Html::EMPTY;
        self.customer_display = bilibi_ui::Html::EMPTY;
        if let Some(record) = self.record.clone() {
            if !self.editing
                && !self.form.contains_key("customer")
                && !self.form.contains_key("customer_search")
            {
                let kind = text(&record.facts, "customer_kind");
                let id = record.facts["customer_id"].as_i64().unwrap_or(0);
                if id > 0 && matches!(kind, "company" | "person") {
                    self.form.insert("customer".into(), format!("{kind}:{id}"));
                }
            }
            self.customer_display = self.customer_pill(db, scope, &record).await?;
            if self.manage
                && record.status == "draft"
                && matches!(self.kind, "quotation" | "order")
                && self.editing_line.is_none()
            {
                let picker = self
                    .customer_picker_html(db, scope, "doc-customer", &self.customer_errors())
                    .await?;
                self.customer_display = Form {
                    id: "doc-customer-form",
                    event: "customer_lookup",
                    change: true,
                    class: "",
                    body: picker,
                    actions: bilibi_ui::Html::EMPTY,
                }
                .submit_event("")
                .map_err(|_| Error::Internal)?;
            }
        }
        if self.editing && matches!(self.kind, "quotation" | "order") {
            self.apply_customer_choice(db, scope).await?;
            self.customer_picker = self
                .customer_picker_html(db, scope, "form-customer", &self.customer_errors())
                .await?;
        }
        Ok(())
    }

    fn customer_errors(&self) -> Vec<String> {
        self.errors
            .get("customer")
            .cloned()
            .or_else(|| self.errors.get("customer_code").cloned())
            .or_else(|| self.errors.get("customer_kind").cloned())
            .unwrap_or_default()
    }

    async fn customer_pill(
        &self,
        db: &mut Db,
        scope: &Scope,
        record: &crate::Record,
    ) -> Result<bilibi_ui::Html> {
        let kind = text(&record.facts, "customer_kind");
        let id = record.facts["customer_id"].as_i64().unwrap_or(0);
        if id > 0 && matches!(kind, "company" | "person") {
            let resolved = self
                .records
                .resolve(db, scope, &[Reference::new(kind, id.to_string())])
                .await?;
            if let Some(found) = resolved.first() {
                return render(&found.pill("customer-chosen", self.framed));
            }
        }
        Ok(bilibi_ui::Html::text(text(&record.facts, "customer_code")))
    }

    async fn customer_picker_html(
        &self,
        db: &mut Db,
        scope: &Scope,
        id: &str,
        errors: &[String],
    ) -> Result<bilibi_ui::Html> {
        let query = self
            .form
            .get("customer_search")
            .cloned()
            .unwrap_or_default();
        let chosen = self.form.get("customer").cloned();
        let mut selected = None;
        if let Some(value) = chosen.as_deref() {
            if let Some((kind, raw)) = value.split_once(':') {
                if matches!(kind, "company" | "person")
                    && raw.parse::<i64>().ok().is_some_and(|n| n > 0)
                {
                    let resolved = self
                        .records
                        .resolve(db, scope, &[Reference::new(kind, raw)])
                        .await?;
                    if let Some(found) = resolved.first() {
                        selected = Some((value, found.pill(format!("{id}-chosen"), self.framed)));
                    }
                }
            }
        }
        let hits = if selected.is_none() && !query.is_empty() {
            self.records
                .search(db, scope, &["company", "person"], &query)
                .await?
        } else {
            vec![]
        };
        let label = if self.kind == "quotation" {
            "Customer *"
        } else {
            "Customer"
        };
        render(&RecordPicker::new(
            id,
            "form",
            "customer",
            label,
            &query,
            &self.records.picker_hits(&hits),
            selected,
            ("pick_customer", "clear_customer"),
            errors.to_vec(),
        ))
    }

    pub(super) async fn apply_customer_choice(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        let Some(raw) = self.form.get("customer").cloned() else {
            return Ok(());
        };
        let Some((kind, id)) = raw.split_once(':') else {
            return Ok(());
        };
        let id = id.parse::<i64>().unwrap_or(0);
        let party = match kind {
            "company" => {
                PartyId::Organisation(OrganisationId::new(id).map_err(|_| Error::Invalid)?)
            }
            "person" => PartyId::Person(PersonId::new(id).map_err(|_| Error::Invalid)?),
            _ => return Ok(()),
        };
        let client = db.get().await?;
        let identity = self.parties.party_identity(&**client, scope, party).await?;
        self.form
            .insert("customer_kind".into(), identity.record_kind().to_owned());
        self.form.insert("customer_code".into(), identity.code);
        Ok(())
    }

    pub(super) async fn save_customer(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let Some(record) = self.record.clone() else {
            return Ok(());
        };
        if self.editing || record.status != "draft" {
            return Ok(());
        }
        let kind = self.form.get("customer_kind").cloned().unwrap_or_default();
        let code = self.form.get("customer_code").cloned().unwrap_or_default();
        if kind.is_empty() || code.is_empty() {
            return Ok(());
        }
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
            "customer_kind": kind,
            "customer_code": code,
        });
        match self.contracts.submit(db, &call, input).await {
            Ok(_) => {
                self.flash = Some((bilibi_ui::StatusKind::Success, "Saved.".into()));
                self.form.remove("customer");
                self.form.remove("customer_search");
                self.errors.remove("customer");
            }
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                self.errors = place_errors(fields);
                self.flash = Some((
                    bilibi_ui::StatusKind::Error,
                    "The record was not saved. Check the fields below.".into(),
                ));
            }
            Err(error) => {
                self.flash = Some((
                    bilibi_ui::StatusKind::Error,
                    format!(
                        "The record was not saved. {}",
                        super::contract_error_message(&error)
                    ),
                ));
            }
        }
        Ok(())
    }

    pub(super) async fn fill_product_lines(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        if self.editing && matches!(self.kind, "quotation" | "order") {
            let Some(company) = self.writing_company(scope) else {
                return Ok(());
            };
            for index in 0..self.line_count {
                self.fill_one_line(db, scope, company, index).await?;
            }
        }
        if self.editing_line.is_some() {
            if let Some(record) = self.record.clone() {
                self.fill_draft_line(db, scope, &record).await?;
            }
        }
        Ok(())
    }

    async fn fill_one_line(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        index: usize,
    ) -> Result<()> {
        let Some(id) = self
            .form
            .get(&format!("line_{index}_product"))
            .and_then(|value| value.strip_prefix("product:"))
            .and_then(|id| id.parse::<i64>().ok())
            .filter(|id| *id > 0)
        else {
            return Ok(());
        };
        let unit_key = format!("line_{index}_unit");
        let description_key = format!("line_{index}_description");
        let price_key = format!("line_{index}_unit_price");
        let needs_unit = self.form.get(&unit_key).is_none_or(|v| v.is_empty());
        let needs_description = self.form.get(&description_key).is_none_or(|v| v.is_empty());
        let needs_price = self.form.get(&price_key).is_none_or(|v| v.is_empty());
        if !needs_unit && !needs_description && !needs_price {
            return Ok(());
        }
        let quantity = self
            .form
            .get(&format!("line_{index}_quantity"))
            .and_then(|s| Decimal::from_str(s.trim()).ok())
            .filter(|d| *d > Decimal::ZERO)
            .unwrap_or(Decimal::ONE);
        let (name, unit, price) = self
            .resolve_product_defaults(
                db,
                scope,
                company,
                id,
                self.form.get("customer_kind").map_or("", String::as_str),
                self.form.get("customer_code").map_or("", String::as_str),
                self.form.get("currency_code").map_or("", String::as_str),
                self.form.get("price_on").map_or("", String::as_str),
                quantity,
            )
            .await?;
        if needs_description {
            self.form.insert(description_key, name);
        }
        if needs_unit {
            self.form.insert(unit_key, unit);
        }
        if needs_price {
            if let Some(price) = price {
                self.form.insert(price_key.clone(), price);
                self.errors.remove(&price_key);
            } else {
                self.errors.insert(price_key, vec![NO_PRICE.into()]);
            }
        }
        Ok(())
    }

    async fn fill_draft_line(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        record: &crate::Record,
    ) -> Result<()> {
        let Some(id) = self
            .line_form
            .get("product")
            .and_then(|value| value.strip_prefix("product:"))
            .and_then(|id| id.parse::<i64>().ok())
            .filter(|id| *id > 0)
        else {
            return Ok(());
        };
        let needs_unit = self.line_form.get("unit").is_none_or(|v| v.is_empty());
        let needs_description = self
            .line_form
            .get("description")
            .is_none_or(|v| v.is_empty());
        let needs_price = self
            .line_form
            .get("unit_price")
            .is_none_or(|v| v.is_empty());
        if !needs_unit && !needs_description && !needs_price {
            return Ok(());
        }
        let quantity = self
            .line_form
            .get("quantity")
            .and_then(|s| Decimal::from_str(s.trim()).ok())
            .filter(|d| *d > Decimal::ZERO)
            .unwrap_or(Decimal::ONE);
        let (name, unit, price) = self
            .resolve_product_defaults(
                db,
                scope,
                record.company_id,
                id,
                text(&record.facts, "customer_kind"),
                text(&record.facts, "customer_code"),
                text(&record.facts, "currency_code"),
                text(&record.facts, "price_on"),
                quantity,
            )
            .await?;
        if needs_description {
            self.line_form.insert("description".into(), name);
        }
        if needs_unit {
            self.line_form.insert("unit".into(), unit);
        }
        if needs_price {
            if let Some(price) = price {
                self.line_form.insert("unit_price".into(), price);
                self.line_errors.remove("unit_price");
            } else {
                self.line_errors
                    .insert("unit_price".into(), vec![NO_PRICE.into()]);
            }
        }
        Ok(())
    }

    pub(super) async fn product_pickers(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        self.pickers.clear();
        if !self.editing || matches!(self.kind, "delivery" | "return") {
            return Ok(());
        }
        if self.writing_company(scope).is_none() {
            return Ok(());
        }
        for i in 0..self.line_count {
            let key = format!("line_{i}_product");
            let query = self
                .form
                .get(&format!("{key}_search"))
                .cloned()
                .unwrap_or_default();
            let chosen = self.form.get(&key).cloned();
            let mut selected = None;
            if let Some(value) = chosen.as_deref() {
                if let Some(id) = value
                    .strip_prefix("product:")
                    .and_then(|id| id.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                {
                    let resolved = self
                        .records
                        .resolve(db, scope, &[Reference::new("product", id.to_string())])
                        .await?;
                    if let Some(record) = resolved.first() {
                        selected = Some((
                            value,
                            record.pill(format!("product-{i}-chosen"), self.framed),
                        ));
                    }
                }
            }
            let hits = if selected.is_none() && !query.is_empty() {
                self.records.search(db, scope, &["product"], &query).await?
            } else {
                vec![]
            };
            self.pickers.push(render(&RecordPicker::new(
                &format!("product-{i}"),
                "form",
                &key,
                "Product (optional)",
                &query,
                &self.records.picker_hits(&hits),
                selected,
                (&format!("pick_product_{i}"), &format!("clear_product_{i}")),
                self.errors.get(&key).cloned().unwrap_or_default(),
            ))?);
        }
        Ok(())
    }

    pub(super) async fn draft_line_picker(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        self.line_picker = bilibi_ui::Html::EMPTY;
        if self.editing_line.is_none() || self.record.is_none() {
            return Ok(());
        }
        let query = self
            .line_form
            .get("product_search")
            .cloned()
            .unwrap_or_default();
        let chosen = self.line_form.get("product").cloned();
        let mut selected = None;
        if let Some(value) = chosen.as_deref() {
            if let Some(id) = value
                .strip_prefix("product:")
                .and_then(|id| id.parse::<i64>().ok())
                .filter(|id| *id > 0)
            {
                let resolved = self
                    .records
                    .resolve(db, scope, &[Reference::new("product", id.to_string())])
                    .await?;
                if let Some(record) = resolved.first() {
                    selected = Some((value, record.pill("draft-line-product-chosen", self.framed)));
                }
            }
        }
        let hits = if selected.is_none() && !query.is_empty() {
            self.records.search(db, scope, &["product"], &query).await?
        } else {
            vec![]
        };
        self.line_picker = render(&RecordPicker::new(
            "draft-line-product",
            "line",
            "product",
            "Product (optional)",
            &query,
            &self.records.picker_hits(&hits),
            selected,
            ("pick_draft_line_product", "clear_draft_line_product"),
            self.line_errors.get("product").cloned().unwrap_or_default(),
        ))?;
        Ok(())
    }

    pub(super) async fn name_actors(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        if self.history.is_empty() {
            return Ok(());
        }
        let mut refs = Vec::new();
        for row in &self.history {
            for key in ["user_id", "impersonator_id"] {
                if let Some(id) = row[key].as_i64().filter(|id| *id > 0) {
                    if let Ok(principal) = PrincipalRef::new(PrincipalKind::User, id) {
                        refs.push(principal);
                    }
                }
            }
        }
        let client = db.get().await?;
        let ranked = self
            .directory
            .rank(&**client, scope, &refs, &Query::default())
            .await
            .ok();
        for row in &mut self.history {
            let user = actor_label(row["user_id"].as_i64().unwrap_or(0), ranked.as_ref());
            row["user_label"] = json!(user);
            if let Some(id) = row["impersonator_id"].as_i64().filter(|id| *id > 0) {
                row["impersonator_label"] = json!(actor_label(id, ranked.as_ref()));
            }
        }
        Ok(())
    }
}

fn actor_label(id: i64, ranked: Option<&bilibi_principal_directory::Ranked>) -> String {
    if id <= 0 {
        return format!("Account {id}");
    }
    let Ok(principal) = PrincipalRef::new(PrincipalKind::User, id) else {
        return format!("Account {id}");
    };
    ranked
        .map(|ranked| ranked.label(principal))
        .unwrap_or_else(|| principal.durable_label())
}

pub(super) fn place_line_errors(
    fields: std::collections::BTreeMap<String, Vec<String>>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut placed = std::collections::BTreeMap::new();
    for (key, messages) in fields {
        let field = key.rsplit('.').next().unwrap_or(key.as_str()).to_owned();
        let slot = if line_label(&field).is_some() {
            field.clone()
        } else {
            key
        };
        let label = line_label(&field).or_else(|| header_label(&slot));
        let sentences: Vec<String> = messages
            .iter()
            .map(|message| {
                label
                    .map(|label| bilibi_ui::error_sentence(label, message))
                    .unwrap_or_else(|| message.clone())
            })
            .collect();
        placed
            .entry(slot)
            .or_insert_with(Vec::new)
            .extend(sentences);
    }
    placed
}

pub(super) fn place_errors(
    fields: std::collections::BTreeMap<String, Vec<String>>,
) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut placed = std::collections::BTreeMap::new();
    for (key, messages) in fields {
        let (slot, label) = error_slot(&key);
        let sentences: Vec<String> = messages
            .iter()
            .map(|message| {
                label
                    .map(|label| bilibi_ui::error_sentence(label, message))
                    .unwrap_or_else(|| message.clone())
            })
            .collect();
        placed
            .entry(slot)
            .or_insert_with(Vec::new)
            .extend(sentences);
    }
    placed
}

pub(super) fn shows_beside_field(key: &str) -> bool {
    key == "customer"
        || key.starts_with("line_")
        || header_label(key).is_some()
        || line_label(key).is_some()
}

fn error_slot(key: &str) -> (String, Option<&'static str>) {
    if key == "customer_code" || key == "customer_kind" {
        return ("customer".into(), Some("Customer"));
    }
    if let Some(rest) = key.strip_prefix("lines.") {
        if let Some((index, field)) = rest.split_once('.') {
            if index.parse::<usize>().is_ok() {
                return (format!("line_{index}_{field}"), line_label(field));
            }
        }
    }
    (key.to_owned(), header_label(key))
}

fn header_label(key: &str) -> Option<&'static str> {
    Some(match key {
        "customer" => "Customer",
        "currency_code" => "Currency",
        "company_id" => "Company",
        "price_on" => "Pricing date",
        "valid_until" => "Valid until",
        "reference" => "Reference",
        "order_number" => "Sales order number",
        "ship_to" => "Ship-to address",
        "reason" => "Return reason",
        "incoterm_code" => "Incoterm",
        "payment_term_code" => "Payment term",
        "lines" => return None,
        _ => return None,
    })
}

fn line_label(key: &str) -> Option<&'static str> {
    Some(match key {
        "description" => "Description",
        "quantity" => "Quantity",
        "unit" => "Unit",
        "unit_price" => "Unit price",
        "tax_code" => "Tax code",
        "tax_rate" => "Tax rate (%)",
        "product_id" => "Product (optional)",
        _ => return None,
    })
}
