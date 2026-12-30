//! Customer and product pickers, product line defaults, and field-level error
//! placement.
use super::{contract_error_message, documents::DocState, render};
use crate::{contributions::PAGES, prepare::text, tax::default_tax, MANAGE};
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_records::Reference;
use bilibi_tenancy::Scope;
use bilibi_ui::{CommitOutcome, CommitStatus, Form, Html, RecordPicker};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    str::FromStr,
};

/// The order form's own pricing switch; its default follows the company setting.
pub(super) const PRICES_INCLUDE_TAX: &str = "prices_include_tax";
const PRICES_INCLUDE_TAX_BASELINE: &str = "prices_include_tax_baseline";

#[derive(Default)]
pub(super) struct LineTaxState {
    pub(super) grid_default: Option<bilibi_ports::TaxCode>,
    pub(super) overrides: HashSet<String>,
    prices_include_tax_company: Option<i64>,
}

impl LineTaxState {
    pub(super) fn clear(&mut self) {
        *self = Self::default();
    }

    fn reset_prices_include_tax(&mut self) {
        self.overrides.remove(PRICES_INCLUDE_TAX);
        self.prices_include_tax_company = None;
    }

    pub(super) fn reconcile_posted_prices_include_tax(
        &mut self,
        previous: &HashMap<String, String>,
        next: &mut HashMap<String, String>,
    ) {
        let baseline = next.remove(PRICES_INCLUDE_TAX_BASELINE);
        let Some(value) = next.get_mut(PRICES_INCLUDE_TAX) else {
            return;
        };
        let reference = baseline
            .as_deref()
            .or_else(|| previous.get(PRICES_INCLUDE_TAX).map(String::as_str));
        if reference.is_some_and(|shown| shown != value.as_str()) {
            self.overrides.insert(PRICES_INCLUDE_TAX.into());
        } else if !self.overrides.contains(PRICES_INCLUDE_TAX) {
            if let Some(current) = previous.get(PRICES_INCLUDE_TAX) {
                *value = current.clone();
            }
        }
    }

    fn needs_prices_include_tax_default(
        &mut self,
        form: &HashMap<String, String>,
        company: i64,
    ) -> bool {
        if !form.contains_key(PRICES_INCLUDE_TAX) {
            self.overrides.remove(PRICES_INCLUDE_TAX);
            return true;
        }
        !self.overrides.contains(PRICES_INCLUDE_TAX)
            && self.prices_include_tax_company != Some(company)
    }

    fn record_prices_include_tax_default(
        &mut self,
        form: &mut HashMap<String, String>,
        company: i64,
        inclusive: bool,
    ) {
        form.insert(PRICES_INCLUDE_TAX.into(), inclusive.to_string());
        self.prices_include_tax_company = Some(company);
    }
}

const NO_PRICE: &str =
    "No default price found. Choose currency and pricing date or enter a unit price.";

impl DocState {
    pub(super) async fn load_line_tax(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        self.line_tax.grid_default = None;
        let company = if self.editing {
            self.writing_company(scope)
        } else {
            self.record
                .as_ref()
                .filter(|r| self.can_edit_draft_lines(r))
                .map(|r| r.company_id)
        };
        let Some(company) = company else {
            self.tax_codes = None;
            self.line_tax.reset_prices_include_tax();
            return Ok(());
        };
        self.tax_codes = self.sales.tax_codes(db, scope, company).await?;
        if self.copies_quotation() {
            self.line_tax.reset_prices_include_tax();
            self.form.remove(PRICES_INCLUDE_TAX);
            return Ok(());
        }
        let reload_inclusive = self.editing
            && self.kind == "order"
            && self
                .line_tax
                .needs_prices_include_tax_default(&self.form, company);
        if !reload_inclusive && self.tax_codes.is_none() {
            return Ok(());
        }
        let client = db.get().await?;
        // The same default Post counter sale applies, so Save draft and Post
        // counter sale price the lines alike until the person flips it.
        if reload_inclusive {
            let inclusive = crate::counter_settings::prices_include_tax(&**client, scope, company)
                .await
                .map_err(|_| Error::Internal)?;
            self.line_tax
                .record_prices_include_tax_default(&mut self.form, company, inclusive);
        }
        let Some(codes) = self.tax_codes.as_deref() else {
            return Ok(());
        };
        let company_code = crate::counter_settings::default_tax_code(&**client, scope, company)
            .await
            .map_err(|_| Error::Internal)?;
        if !self.editing {
            // Worksheet defaults only seed newly added rows, including spreadsheet pastes.
            self.line_tax.grid_default = default_tax(codes, None, company_code.as_deref()).cloned();
            return Ok(());
        }
        let lines: Vec<_> = (0..self.line_count)
            .map(|i| {
                let code = format!("line_{i}_tax_code");
                let rate = format!("line_{i}_tax_rate");
                let automatic_code = !self.line_tax.overrides.contains(&code);
                (
                    code,
                    rate,
                    automatic_code,
                    self.form
                        .get(&format!("line_{i}_product"))
                        .filter(|_| automatic_code)
                        .and_then(|value| value.strip_prefix("product:"))
                        .and_then(|id| id.parse::<i64>().ok()),
                )
            })
            .collect();
        let ids: Vec<_> = lines.iter().filter_map(|(_, _, _, id)| *id).collect();
        let rules =
            crate::product_rules::tax_defaults(&**client, scope.tenant(), company, &ids).await?;
        for (code, rate, automatic_code, product) in lines {
            let tax = if automatic_code {
                let product_code = product.and_then(|id| rules.get(&id));
                let tax = default_tax(
                    codes,
                    product_code.map(String::as_str),
                    company_code.as_deref(),
                );
                self.form
                    .insert(code, tax.map_or("NONE", |t| &t.code).into());
                tax
            } else {
                default_tax(codes, self.form.get(&code).map(String::as_str), None)
            };
            if !self.line_tax.overrides.contains(&rate) {
                self.form.insert(
                    rate,
                    tax.map(|t| t.rate.normalize().to_string())
                        .unwrap_or_default(),
                );
            }
        }
        Ok(())
    }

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
        self.customer_picker = Html::EMPTY;
        self.customer_display = Html::EMPTY;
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
                && !crate::external::is_marked(&record)
            {
                let mut errors = self.customer_errors();
                if let CommitStatus::Error(msg) = self.statuses.get("customer") {
                    if !errors.contains(&msg) {
                        errors.push(msg);
                    }
                }
                let picker = self
                    .customer_picker_html(db, scope, "doc-customer", &errors, true)
                    .await?;
                let mut out = Form {
                    id: "doc-customer-form",
                    event: "customer_lookup",
                    change: true,
                    class: "",
                    body: picker,
                    actions: Html::EMPTY,
                }
                .submit_event("")
                .map_err(|_| Error::Internal)?;
                out.push(&render(&CommitOutcome::saved(
                    "doc-customer-status",
                    self.statuses.get("customer"),
                ))?);
                self.customer_display = out;
            }
        }
        if self.editing && matches!(self.kind, "quotation" | "order") {
            self.apply_customer_choice(db, scope).await?;
            self.customer_picker = self
                .customer_picker_html(db, scope, "form-customer", &self.customer_errors(), false)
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
    ) -> Result<Html> {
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
        let code = text(&record.facts, "customer_code");
        let name = self
            .customer_names
            .get(code)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| text(&record.facts, "customer_name"));
        super::customer_cell(name, code)
    }

    async fn customer_picker_html(
        &self,
        db: &mut Db,
        scope: &Scope,
        id: &str,
        errors: &[String],
        in_fact: bool,
    ) -> Result<Html> {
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
        let mut choices = self.records.picker_hits(&hits);
        let name = query.trim();
        if selected.is_none()
            && !name.is_empty()
            && self.editing
            && self.kind == "quotation"
            && bilibi_authz::holds(&**db.get().await?, scope, bilibi_company::CREATE).await?
        {
            choices.push(bilibi_ui::PickerHit {
                value: format!("new-company:{name}"),
                label: format!("Create company “{name}”"),
                kind_label: String::new(),
                instant: None,
            });
        }
        let mut picker = RecordPicker::new(
            id,
            "form",
            "customer",
            "Customer",
            &query,
            &choices,
            selected,
            ("pick_customer", "clear_customer"),
            errors.to_vec(),
        );
        if in_fact {
            picker = picker.in_fact();
        } else if self.kind == "quotation" {
            picker = picker.required();
        }
        render(&picker)
    }

    pub(super) async fn pick_customer_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        raw: &str,
    ) -> Result<()> {
        let created;
        let raw = if let Some(name) = raw.strip_prefix("new-company:") {
            if !self.editing
                || self.kind != "quotation"
                || self.form.get("customer_search").map(|query| query.trim()) != Some(name)
                || name.is_empty()
            {
                return Ok(());
            }
            let call = Call {
                scope,
                credential,
                service: PAGES,
                event: "pick_customer",
                contract: "core.company.create",
            };
            let result = match self
                .contracts
                .submit(db, &call, json!({"name": name}))
                .await
            {
                Ok(result) => result,
                Err(error) => {
                    self.errors
                        .insert("customer".into(), vec![contract_error_message(&error)]);
                    return Ok(());
                }
            };
            let id = result["result"]["record"]["id"]
                .as_i64()
                .ok_or(Error::Internal)?;
            created = format!("company:{id}");
            created.as_str()
        } else {
            raw
        };
        let Some((kind, id_str)) = raw.split_once(':') else {
            return Err(Error::Invalid);
        };
        if !matches!(kind, "company" | "person")
            || id_str.parse::<i64>().ok().is_none_or(|id| id < 1)
        {
            return Err(Error::Invalid);
        }
        let client = db.get().await?;
        self.records
            .check(&**client, scope, kind, id_str)
            .await?
            .map_err(|_| Error::Forbidden)?;
        let prev_customer = self.form.get("customer").cloned();
        let next_customer = format!("{kind}:{id_str}");
        self.form.insert("customer".into(), next_customer.clone());
        self.form.remove("customer_search");
        self.errors.remove("customer");
        self.errors.remove("customer_code");
        self.errors.remove("customer_kind");
        if self.editing {
            self.flash = None;
            if prev_customer.as_deref() != Some(next_customer.as_str()) {
                self.form.remove("contact");
                self.form.remove("contact_search");
            }
        }
        self.apply_customer_choice(db, scope).await?;
        self.save_customer(db, scope, credential).await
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
        let contract = if self.kind == "quotation" {
            "commerce.sales.quotation.update"
        } else {
            "commerce.sales.order.update"
        };
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event: "pick_customer",
            contract,
        };
        let mut input = json!({
            "company_id": record.company_id,
            "id": record.id,
            "revision": record.revision,
            "customer_kind": kind,
            "customer_code": code,
        });
        let changed = kind != text(&record.facts, "customer_kind")
            || code != text(&record.facts, "customer_code");
        if self.kind == "quotation" && changed && record.facts["contact_id"].as_i64().is_some() {
            input["contact_id"] = Value::Null;
        }
        let mut repriced = false;
        if changed {
            if let Some(lines) = self.reprice_header_lines(db, scope, &record, false).await? {
                input["lines"] = json!(lines);
                repriced = true;
            }
        }
        let status = match self.contracts.submit(db, &call, input).await {
            Ok(_) => {
                if repriced {
                    self.grid_generation += 1;
                }
                self.form.remove("customer");
                self.form.remove("customer_search");
                self.errors.remove("customer");
                CommitStatus::Saved
            }
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                self.errors = place_errors(fields);
                let reasons: Vec<&str> =
                    self.errors.values().flatten().map(String::as_str).collect();
                CommitStatus::refusal("customer", &code, &reasons)
            }
            Err(error) => CommitStatus::Error(contract_error_message(&error)),
        };
        self.statuses.put("customer", status);
        Ok(())
    }

    pub(super) async fn handle_product_picker_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        event: &str,
        v: &Value,
    ) -> Result<()> {
        let Some(company) = self.writing_company(scope) else {
            return Ok(());
        };
        let c = db.get().await?;
        crate::companies::holds(&**c, scope, company, MANAGE).await?;
        let index = event
            .rsplit('_')
            .next()
            .and_then(|s| s.parse::<usize>().ok())
            .filter(|i| *i < self.line_count)
            .ok_or(Error::Invalid)?;
        let key = format!("line_{index}_product");
        if event.starts_with("pick_") {
            let id_str = text(v, "record")
                .strip_prefix("product:")
                .ok_or(Error::Invalid)?;
            let c = db.get().await?;
            self.records
                .check(&**c, scope, "product", id_str)
                .await?
                .map_err(|_| Error::Forbidden)?;
            let id = id_str.parse::<i64>().map_err(|_| Error::Invalid)?;
            self.line_prices.reset_line(index);
            self.form.insert(key, format!("product:{id}"));
            let qty = self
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
                    qty,
                )
                .await?;
            self.form.insert(format!("line_{index}_description"), name);
            self.form.insert(format!("line_{index}_unit"), unit);
            if let Some(p) = price {
                self.form.insert(format!("line_{index}_unit_price"), p);
                self.errors.remove(&format!("line_{index}_unit_price"));
            } else {
                self.form.remove(&format!("line_{index}_unit_price"));
                self.errors
                    .insert(format!("line_{index}_unit_price"), vec![NO_PRICE.into()]);
            }
        } else {
            self.line_prices.reset_line(index);
            self.form.remove(&key);
            self.form.remove(&format!("{key}_search"));
            for fact in ["description", "unit", "unit_price"] {
                self.form.remove(&format!("line_{index}_{fact}"));
            }
            self.errors.remove(&format!("line_{index}_unit_price"));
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
        let needs_price = !self.line_prices.is_overridden(index);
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
                self.form.remove(&price_key);
                self.errors.insert(price_key, vec![NO_PRICE.into()]);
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
}

pub(super) fn place_errors(fields: BTreeMap<String, Vec<String>>) -> BTreeMap<String, Vec<String>> {
    let mut placed = BTreeMap::new();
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
        let entry = placed.entry(slot).or_insert_with(Vec::new);
        for sentence in sentences {
            if !entry.contains(&sentence) {
                entry.push(sentence);
            }
        }
    }
    placed
}

pub(super) fn shows_beside_field(key: &str) -> bool {
    key == "customer"
        || key == "product"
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
                let slot_field = if field == "product_id" {
                    "product"
                } else {
                    field
                };
                return (format!("line_{index}_{slot_field}"), line_label(field));
            }
        }
    }
    (key.to_owned(), header_label(key))
}

fn header_label(key: &str) -> Option<&'static str> {
    Some(match key {
        "customer" => "Customer",
        "contact_id" => "Contact",
        "currency_code" => "Currency",
        "company_id" => "Company",
        "price_on" => "Pricing date",
        "valid_until" => "Valid until",
        "reference" => "Reference",
        "quotation_number" => "Accepted quotation number",
        "order_number" => "Sales order number",
        "ship_to" => "Ship-to address",
        "reason" => "Return reason",
        "incoterm_code" => "Incoterm",
        "payment_term_code" => "Payment term",
        "lines" => return None,
        _ => return None,
    })
}

pub(super) fn line_label(key: &str) -> Option<&'static str> {
    Some(match key {
        "description" => "Description",
        "quantity" => "Quantity",
        "unit" => "Unit",
        "unit_price" => "Unit price",
        "tax_code" => "Tax code",
        "tax_rate" => "Tax rate (%)",
        "product_id" | "product" => "Product",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_tax_prefers_active_product_then_active_company() {
        let mut codes = [6, 8].map(|rate| bilibi_ports::TaxCode {
            code: format!("T{rate}"),
            rate: Decimal::from(rate),
            name: String::new(),
        });
        for (product, company, expected) in [
            (Some(" t6 "), Some("T8"), Some(("T6", 6))),
            (None, Some("t8"), Some(("T8", 8))),
            (None, None, None),
            (Some("OLD"), Some("T8"), Some(("T8", 8))),
            (Some("OLD"), Some("INACTIVE"), None),
        ] {
            assert_eq!(
                default_tax(&codes, product, company).map(|tax| (tax.code.as_str(), tax.rate)),
                expected.map(|(code, rate)| (code, Decimal::from(rate))),
            );
        }

        codes[0].rate = Decimal::from(7);
        assert_eq!(
            default_tax(&codes, Some("T6"), Some("T8")).map(|tax| tax.rate),
            Some(Decimal::from(7)),
        );
    }
}
