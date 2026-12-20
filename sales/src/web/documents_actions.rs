//! Event handling and contract submission for quotations, sales orders, deliveries and returns.
use super::{
    contract_error_message, custom_ui, documents::DocState, path_for_kind, posted, review_refusal,
};
use crate::{contributions::PAGES, custom, prepare::text, MANAGE};
use bilibi_agent_api::page::Call;
use bilibi_custom_fields::Kind;
use bilibi_database::{Db, Error, Result};
use bilibi_grid::PageColumns;
use bilibi_tenancy::Scope;
use bilibi_ui::{params, StatusKind};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::str::FromStr;

impl DocState {
    pub(super) fn input(&self, s: &Scope) -> Value {
        let Some(company) = self.writing_company(s) else {
            return json!({});
        };
        let mut v = json!({ "company_id": company });
        let mut shipping_patch = serde_json::Map::new();
        for (k, val) in &self.form {
            if k == "company_id"
                || k == "contact"
                || k == "contact_search"
                || k.starts_with("line_")
                || k.starts_with("cf_")
                || val.is_empty()
            {
                continue;
            }
            if let Some(ship_key) = k.strip_prefix("ship_") {
                if ship_key == "container_count" {
                    if let Ok(n) = val.trim().parse::<i64>() {
                        shipping_patch.insert(ship_key.to_owned(), json!(n));
                    } else {
                        shipping_patch.insert(ship_key.to_owned(), json!(val));
                    }
                } else {
                    shipping_patch.insert(ship_key.to_owned(), json!(val));
                }
            } else {
                v[k] = json!(val);
            }
        }
        if !shipping_patch.is_empty() && self.kind == "order" {
            v["shipping"] = Value::Object(shipping_patch);
        }
        let custom_pairs = custom_ui::custom_pairs_from_form(&self.custom_defs, &self.form);
        if !custom_pairs.is_empty() {
            v["custom"] = json!(custom_pairs);
        }
        if matches!(self.kind, "delivery" | "return") {
            v["order_number"] = json!(self
                .form
                .get("order_number")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0));
            let lines = (0..self.line_count)
                .filter_map(|i| {
                    let quantity = self.form.get(&format!("line_{i}_quantity"))?.trim();
                    if quantity.is_empty() || Decimal::from_str(quantity).is_ok_and(|q| q.is_zero())
                    {
                        return None;
                    }
                    Some(json!({"order_line_number": i + 1, "quantity": quantity}))
                })
                .collect::<Vec<_>>();
            v["lines"] = json!(lines);
            return v;
        }
        if self.kind == "quotation" {
            if let Some(contact) = self.form.get("contact").filter(|s| !s.is_empty()) {
                if let Some(id) = contact
                    .strip_prefix("person:")
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                {
                    v["contact_id"] = json!(id);
                }
            }
        }
        if self.kind == "order" {
            if let Some(q) = self.form.get("quotation_number").filter(|s| !s.is_empty()) {
                v["quotation_number"] = json!(q.parse::<i64>().unwrap_or(0));
                v.as_object_mut().expect("object input").remove("price_on");
            }
        }
        let lines = (0..self.line_count)
            .filter_map(|i| {
                let mut line = json!({});
                for k in ["description", "quantity", "unit", "unit_price", "tax_rate"] {
                    line[k] = json!(self
                        .form
                        .get(&format!("line_{i}_{k}"))
                        .cloned()
                        .unwrap_or_default());
                }
                let tax_code = self
                    .form
                    .get(&format!("line_{i}_tax_code"))
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty());
                line["tax_code"] = json!(tax_code);
                if let Some(code) = self
                    .form
                    .get(&format!("line_{i}_product"))
                    .filter(|s| !s.is_empty())
                {
                    line["product_id"] = json!(code
                        .strip_prefix("product:")
                        .and_then(|id| id.parse::<i64>().ok())
                        .unwrap_or(0));
                }
                if text(&line, "description").is_empty()
                    && line["product_id"].is_null()
                    && text(&line, "quantity").is_empty()
                {
                    None
                } else {
                    Some(line)
                }
            })
            .collect::<Vec<_>>();
        if !lines.is_empty() || v["quotation_number"].is_null() {
            v["lines"] = json!(lines);
        }
        v
    }

    fn apply_posted_form(&mut self, v: &Value) {
        let preserved: Vec<(String, String)> = self
            .form
            .iter()
            .filter(|(k, _)| {
                *k == "contact"
                    || (k.starts_with("line_") && k.ends_with("_product"))
                    || self
                        .custom_defs
                        .iter()
                        .any(|d| d.kind == Kind::Reference && custom::name(&d.key) == **k)
            })
            .filter(|(k, _)| {
                !v.as_object()
                    .is_some_and(|m| m.contains_key(&format!("form[{k}]")))
            })
            .map(|(k, val)| (k.clone(), val.clone()))
            .collect();
        self.form = posted(v);
        for (k, val) in preserved {
            self.form.entry(k).or_insert(val);
        }
    }

    pub(super) async fn submit(
        &mut self,
        db: &mut Db,
        s: &Scope,
        credential: &str,
        event: &str,
        key: &'static str,
        input: Value,
    ) -> Result<bool> {
        let call = Call {
            scope: s,
            credential,
            service: PAGES,
            event,
            contract: key,
        };
        match self.contracts.submit(db, &call, input).await {
            Ok(out) => {
                self.flash = Some((StatusKind::Success, "Saved.".into()));
                self.editing = false;
                self.errors.clear();
                self.form.clear();
                if self.id.is_none() {
                    if let Some(id) = out["id"].as_i64().or_else(|| out["result"]["id"].as_i64()) {
                        self.redirect = Some(format!("{}/{id}", path_for_kind(self.kind)));
                    }
                }
                Ok(true)
            }
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                self.errors = fields;
                self.flash = Some((
                    StatusKind::Error,
                    "The record was not saved. Check the fields below.".into(),
                ));
                Ok(false)
            }
            Err(e) => {
                self.flash = Some((
                    StatusKind::Error,
                    format!("The record was not saved. {}", contract_error_message(&e)),
                ));
                Ok(false)
            }
        }
    }

    pub(super) async fn event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        let event = text(v, "type");
        if self
            .handle_email_event(db, scope, credential, event, v)
            .await?
        {
            return Ok(());
        }
        if event.starts_with("pick_product_") || event.starts_with("clear_product_") {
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
                    self.errors.insert(
                        format!("line_{index}_unit_price"),
                        vec!["No default price found. Choose currency and pricing date or enter a unit price.".into()],
                    );
                }
            } else {
                self.form.remove(&key);
                self.form.remove(&format!("{key}_search"));
                for fact in ["description", "unit", "unit_price"] {
                    self.form.remove(&format!("line_{index}_{fact}"));
                }
                self.errors.remove(&format!("line_{index}_unit_price"));
            }
            return Ok(());
        }

        match event {
            "clear-flash" => self.flash = None,
            "open_preview" => self.previewing = true,
            "close_preview" => self.previewing = false,
            "filters" => {
                self.company_touched = true;
                self.list.apply_filters(
                    &params::form_values_checked(v, "filters", params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
                if let Some(posted) = v.get("filters[company][]").and_then(Value::as_array) {
                    let mut ids = Vec::new();
                    for item in posted.iter().filter_map(Value::as_str) {
                        if let Ok(id) = item.trim().parse::<i64>() {
                            if id > 0 {
                                let key = id.to_string();
                                if !ids.contains(&key) {
                                    ids.push(key);
                                }
                            }
                        }
                    }
                    self.list.filters.insert("company".into(), ids.join(","));
                    self.list.page = 1;
                }
            }
            "page" => self.list.put_page(Some(text(v, "page"))),
            "grid" => {
                let query = self.list.to_params();
                self.columns
                    .handle(
                        db,
                        scope,
                        &PageColumns::event_values(v)?,
                        bilibi_grid::ViewCaller {
                            contracts: &self.contracts,
                            credential,
                            service: PAGES,
                            event: "grid",
                            query,
                        },
                    )
                    .await?;
            }
            "new" => self.open_new(),
            bilibi_records::DROP_EVENT => self.receive_drop(db, scope, text(v, "records")).await?,
            "cancel_confirm" => self.pending = None,
            "close" => {
                self.editing = false;
                self.editing_line = None;
                self.pending = None;
                self.errors.clear();
                self.line_errors.clear();
            }
            "draft" => {
                let prev_codes: Vec<Option<String>> = (0..self.line_count)
                    .map(|i| self.form.get(&format!("line_{i}_tax_code")).cloned())
                    .collect();
                self.apply_posted_form(v);
                if let Some(codes) = self.tax_codes.as_deref() {
                    for (i, prev) in prev_codes.iter().enumerate() {
                        let next = self.form.get(&format!("line_{i}_tax_code")).cloned();
                        super::documents_facts::sync_tax_rate_for_code(
                            codes,
                            prev.as_deref(),
                            next.as_deref(),
                            &mut self.form,
                            &format!("line_{i}_tax_rate"),
                        );
                    }
                }
                self.errors.clear();
            }
            "pick_contact" => {
                let id_str = text(v, "record")
                    .strip_prefix("person:")
                    .ok_or(Error::Invalid)?;
                let c = db.get().await?;
                self.records
                    .check(&**c, scope, "person", id_str)
                    .await?
                    .map_err(|_| Error::Forbidden)?;
                let id = id_str.parse::<i64>().map_err(|_| Error::Invalid)?;
                self.form.insert("contact".into(), format!("person:{id}"));
                self.errors.remove("contact_id");
            }
            "clear_contact" => {
                self.form.remove("contact");
                self.form.remove("contact_search");
                self.errors.remove("contact_id");
            }
            "contact_search" => {
                let form = params::form_values_checked(v, "contact_ref", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some(q) = form.get("contact_search") {
                    self.contact_query = q.chars().take(100).collect();
                }
            }
            "pick_quotation_contact" => {
                self.save_quotation_contact(db, scope, credential, Some(text(v, "record")))
                    .await?;
            }
            "clear_quotation_contact" => {
                self.save_quotation_contact(db, scope, credential, None)
                    .await?;
            }
            "pick_create_custom_ref" => {
                let key = text(v, "key");
                let record = text(v, "record");
                self.form.insert(custom::name(key), record.to_owned());
            }
            "clear_create_custom_ref" => {
                let key = text(v, "key");
                let name = custom::name(key);
                self.form.remove(&name);
                self.form.remove(&format!("{name}_search"));
            }
            "add_line" => {
                if self.line_count < 100 {
                    self.line_count += 1;
                }
            }
            "create_quotation" | "create_order" | "create_delivery" | "create_return" => {
                self.apply_posted_form(v);
                if matches!(self.kind, "delivery" | "return") && text(v, "intent") == "load_order" {
                    self.source = None;
                    self.source_requested = true;
                    return Ok(());
                }
                if matches!(self.kind, "delivery" | "return")
                    && self.source.as_ref().is_none_or(|r| {
                        self.form.get("order_number").map(String::as_str) != Some(r.code.as_str())
                    })
                {
                    self.source = None;
                    self.flash = Some((
                        StatusKind::Error,
                        "Load the sales order lines before saving.".into(),
                    ));
                    return Ok(());
                }
                if text(v, "intent") == "add_line" {
                    if self.line_count < 100 {
                        self.line_count += 1;
                    }
                    return Ok(());
                }
                let counter_sale = self.kind == "order" && text(v, "intent") == "post_counter_sale";
                let key = match self.kind {
                    "quotation" => "commerce.sales.quotation.create",
                    "delivery" => "commerce.sales.delivery.create",
                    "return" => "commerce.sales.return.create",
                    _ if counter_sale => "commerce.sales.counter_sale.post",
                    _ => "commerce.sales.order.create",
                };
                if counter_sale {
                    let input = self.input(scope);
                    let call = Call {
                        scope,
                        credential,
                        service: PAGES,
                        event,
                        contract: key,
                    };
                    match self.contracts.preview(db, &call, input.clone()).await {
                        Ok(review) if review["valid"] == true => {
                            self.pending = Some((event.into(), key.into(), input));
                        }
                        Ok(review) => {
                            self.flash = Some((StatusKind::Error, review_refusal(&review)));
                        }
                        Err(e) => {
                            self.flash = Some((StatusKind::Error, contract_error_message(&e)));
                        }
                    }
                } else {
                    self.submit(db, scope, credential, event, key, self.input(scope))
                        .await?;
                }
            }
            "save_quotation_field" | "save_order_field" => {
                self.save_inline_header(db, scope, credential, v).await?;
            }
            "duplicate_quotation" => {
                if self.kind == "quotation" {
                    if let Some(record) = self.record.clone().filter(|r| r.company_id > 0) {
                        let call = Call {
                            scope,
                            credential,
                            service: PAGES,
                            event: "duplicate_quotation",
                            contract: "commerce.sales.quotation.duplicate",
                        };
                        let input = json!({
                            "company_id": record.company_id,
                            "id": record.id,
                        });
                        match self.contracts.submit(db, &call, input).await {
                            Ok(out) => {
                                if let Some(id) =
                                    out["id"].as_i64().or_else(|| out["result"]["id"].as_i64())
                                {
                                    self.redirect =
                                        Some(format!("{}/{id}", path_for_kind(self.kind)));
                                }
                                self.flash =
                                    Some((StatusKind::Success, "Quotation duplicated.".into()));
                            }
                            Err(e) => {
                                self.flash = Some((StatusKind::Error, contract_error_message(&e)));
                            }
                        }
                    }
                }
            }
            "save_shipping_field" => {
                self.save_inline_shipping(db, scope, credential, v).await?;
            }
            "save_quotation_custom" | "save_order_custom" => {
                self.save_inline_custom(db, scope, credential, v).await?;
            }
            "custom_ref_search" => {
                let form = params::form_values_checked(v, "custom_reference", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                if let Some((field, q)) = form
                    .iter()
                    .find_map(|(k, val)| Some((k.strip_suffix("_search")?, val)))
                {
                    self.custom_ref_queries
                        .insert(field.to_owned(), q.chars().take(100).collect());
                }
            }
            "pick_quotation_custom_ref" | "pick_order_custom_ref" => {
                self.save_custom_reference(
                    db,
                    scope,
                    credential,
                    text(v, "key"),
                    Some(text(v, "record")),
                )
                .await?;
            }
            "clear_quotation_custom_ref" | "clear_order_custom_ref" => {
                self.save_custom_reference(db, scope, credential, text(v, "key"), None)
                    .await?;
            }
            "edit_line" => {
                let idx = text(v, "value")
                    .parse::<usize>()
                    .map_err(|_| Error::Invalid)?;
                if let Some(record) = &self.record {
                    if let Some(line) = record.facts["lines"].as_array().and_then(|a| a.get(idx)) {
                        self.editing_line = Some(idx);
                        self.line_errors.clear();
                        self.line_form.clear();
                        if let Some(pid) = line["product_id"].as_i64() {
                            self.line_form
                                .insert("product".into(), format!("product:{pid}"));
                        }
                        for k in [
                            "description",
                            "quantity",
                            "unit",
                            "unit_price",
                            "tax_code",
                            "tax_rate",
                        ] {
                            self.line_form.insert(k.into(), text(line, k).to_owned());
                        }
                    }
                }
            }
            "add_draft_line" => {
                self.editing_line = Some(usize::MAX);
                self.line_errors.clear();
                self.line_form.clear();
            }
            "draft_line_change" => {
                let prev_code = self.line_form.get("tax_code").cloned();
                let keep_product = self.line_form.get("product").cloned();
                self.line_form = v
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, val)| {
                        let key = k.strip_prefix("line[")?.strip_suffix(']')?;
                        Some((key.to_owned(), val.as_str()?.to_owned()))
                    })
                    .collect();
                if let Some(p) = keep_product {
                    self.line_form.entry("product".into()).or_insert(p);
                }
                if let Some(codes) = self.tax_codes.as_deref() {
                    let next_code = self.line_form.get("tax_code").cloned();
                    super::documents_facts::sync_tax_rate_for_code(
                        codes,
                        prev_code.as_deref(),
                        next_code.as_deref(),
                        &mut self.line_form,
                        "tax_rate",
                    );
                }
                self.line_errors.clear();
            }
            "pick_draft_line_product" => {
                let Some(record) = &self.record else {
                    return Ok(());
                };
                let id_str = text(v, "record")
                    .strip_prefix("product:")
                    .ok_or(Error::Invalid)?;
                let c = db.get().await?;
                self.records
                    .check(&**c, scope, "product", id_str)
                    .await?
                    .map_err(|_| Error::Forbidden)?;
                let id = id_str.parse::<i64>().map_err(|_| Error::Invalid)?;
                self.line_form
                    .insert("product".into(), format!("product:{id}"));
                let qty = self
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
                        qty,
                    )
                    .await?;
                self.line_form.insert("description".into(), name);
                self.line_form.insert("unit".into(), unit);
                if let Some(p) = price {
                    self.line_form.insert("unit_price".into(), p);
                    self.line_errors.remove("unit_price");
                }
            }
            "clear_draft_line_product" => {
                self.line_form.remove("product");
                self.line_form.remove("product_search");
            }
            "save_grid_lines" => {
                self.save_grid_lines(db, scope, credential, v).await?;
            }
            "save_draft_line" => {
                let keep_product = self.line_form.get("product").cloned();
                self.line_form = v
                    .as_object()
                    .into_iter()
                    .flatten()
                    .filter_map(|(k, val)| {
                        let key = k.strip_prefix("line[")?.strip_suffix(']')?;
                        Some((key.to_owned(), val.as_str()?.to_owned()))
                    })
                    .collect();
                if let Some(p) = keep_product {
                    self.line_form.entry("product".into()).or_insert(p);
                }
                let Some(record) = self.record.clone() else {
                    return Ok(());
                };
                let Some(idx) = self.editing_line else {
                    return Ok(());
                };
                let mut lines = Self::read_draft_lines_array(&record);
                let tax_code = self
                    .line_form
                    .get("tax_code")
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty());
                let mut line = json!({
                    "description": self.line_form.get("description").cloned().unwrap_or_default(),
                    "quantity": self.line_form.get("quantity").cloned().unwrap_or_default(),
                    "unit": self.line_form.get("unit").cloned().unwrap_or_default(),
                    "unit_price": self.line_form.get("unit_price").cloned().unwrap_or_default(),
                    "tax_code": tax_code,
                    "tax_rate": self.line_form.get("tax_rate").cloned().unwrap_or_default(),
                });
                if let Some(p) = self.line_form.get("product").filter(|s| !s.is_empty()) {
                    line["product_id"] = json!(p
                        .strip_prefix("product:")
                        .and_then(|s| s.parse::<i64>().ok())
                        .unwrap_or(0));
                }
                if idx == usize::MAX {
                    lines.push(line);
                } else if idx < lines.len() {
                    lines[idx] = line;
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
                    event: "save_draft_line",
                    contract,
                };
                let input = json!({
                    "company_id": record.company_id,
                    "id": record.id,
                    "revision": record.revision,
                    "lines": lines,
                });
                match self.contracts.submit(db, &call, input).await {
                    Ok(_) => {
                        self.flash = Some((StatusKind::Success, "Saved.".into()));
                        self.editing_line = None;
                        self.line_form.clear();
                        self.line_errors.clear();
                    }
                    Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                        self.line_errors = fields;
                        self.flash = Some((
                            StatusKind::Error,
                            "The line was not saved. Check the fields below.".into(),
                        ));
                    }
                    Err(e) => {
                        self.flash = Some((StatusKind::Error, contract_error_message(&e)));
                    }
                }
            }
            "remove_line" => {
                let idx = text(v, "value")
                    .parse::<usize>()
                    .map_err(|_| Error::Invalid)?;
                let Some(record) = self.record.clone() else {
                    return Ok(());
                };
                let mut lines = Self::read_draft_lines_array(&record);
                if idx >= lines.len() {
                    return Ok(());
                }
                lines.remove(idx);
                let contract = if self.kind == "quotation" {
                    "commerce.sales.quotation.update"
                } else {
                    "commerce.sales.order.update"
                };
                let call = Call {
                    scope,
                    credential,
                    service: PAGES,
                    event: "remove_line",
                    contract,
                };
                let input = json!({
                    "company_id": record.company_id,
                    "id": record.id,
                    "revision": record.revision,
                    "lines": lines,
                });
                match self.contracts.submit(db, &call, input).await {
                    Ok(_) => {
                        self.flash = Some((StatusKind::Success, "Line removed.".into()));
                        self.editing_line = None;
                    }
                    Err(e) => self.flash = Some((StatusKind::Error, contract_error_message(&e))),
                }
            }
            "quotation_transition"
            | "order_transition"
            | "delivery_transition"
            | "return_transition" => {
                if let Some(record) = self.record.as_ref().filter(|record| record.company_id > 0) {
                    let status = text(v, "form[status]");
                    let reason = text(v, "form[reason]");
                    let input = json!({
                        "company_id": record.company_id,
                        "id": record.id,
                        "revision": record.revision,
                        "status": status,
                        "reason": reason
                    });
                    let key = match self.kind {
                        "quotation" => "commerce.sales.quotation.transition",
                        "delivery" => "commerce.sales.delivery.transition",
                        "return" => "commerce.sales.return.transition",
                        _ => "commerce.sales.order.transition",
                    };
                    let call = Call {
                        scope,
                        credential,
                        service: PAGES,
                        event,
                        contract: key,
                    };
                    match self.contracts.preview(db, &call, input.clone()).await {
                        Ok(review) if review["valid"] == true => {
                            self.pending = Some((event.into(), key.into(), input));
                        }
                        Ok(review) => {
                            self.flash = Some((StatusKind::Error, review_refusal(&review)));
                        }
                        Err(e) => self.flash = Some((StatusKind::Error, e.to_string())),
                    }
                }
            }
            "confirm_action" => {
                if let Some((_event, key, input)) = self.pending.take() {
                    let key = match key.as_str() {
                        "commerce.sales.counter_sale.post" => "commerce.sales.counter_sale.post",
                        "commerce.sales.quotation.transition" => {
                            "commerce.sales.quotation.transition"
                        }
                        "commerce.sales.delivery.transition" => {
                            "commerce.sales.delivery.transition"
                        }
                        "commerce.sales.return.transition" => "commerce.sales.return.transition",
                        _ => "commerce.sales.order.transition",
                    };
                    let call = Call {
                        scope,
                        credential,
                        service: PAGES,
                        event: "confirm_action",
                        contract: key,
                    };
                    match self.contracts.commit(db, &call, input).await {
                        Ok(out) => {
                            if key == "commerce.sales.counter_sale.post" {
                                self.flash =
                                    Some((StatusKind::Success, "Counter sale posted.".into()));
                                self.editing = false;
                                if let Some(id) = out["id"].as_i64().or_else(|| {
                                    out.pointer("/results/0/result/result/id")
                                        .and_then(Value::as_i64)
                                }) {
                                    self.redirect =
                                        Some(format!("{}/{id}", path_for_kind(self.kind)));
                                }
                            } else {
                                self.flash = Some((StatusKind::Success, "Status updated.".into()));
                            }
                        }
                        Err(e) => {
                            self.flash = Some((StatusKind::Error, contract_error_message(&e)))
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}
