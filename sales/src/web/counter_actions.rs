//! Browser events and post/undo submission for the Sales orders Counter tab.
use super::{
    contract_error_message,
    counter::{BasketItem, CounterState, LastCounterSale},
    documents::DocState,
    posted,
};
use crate::{contributions::PAGES, prepare::text};
use bilibi_agent_api::page::Call;
use bilibi_currency::Places;
use bilibi_database::{Db, Error, Result};
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_tenancy::Scope;
use bilibi_ui::StatusKind;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::str::FromStr;

/// A typed amount without its thousands commas. Text with any other comma
/// stays as typed, so the sale refuses it instead of reading `1,25` as 125.
fn plain_amount(typed: &str) -> String {
    bilibi_locale::ungrouped(typed).unwrap_or_else(|| typed.to_owned())
}

const UNDO_ELSEWHERE: &str = "Open the sale you meant to undo in Sales orders.";

impl DocState {
    pub(super) fn can_sell_at_counter(&self) -> bool {
        self.manage && self.confirm
    }

    pub(super) async fn handle_counter_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        v: &Value,
    ) -> Result<bool> {
        match event {
            "counter_company" => {
                let form = posted(v);
                if let Some(co) = form.get("company_id").and_then(|s| s.parse::<i64>().ok()) {
                    if co > 0 {
                        self.company_touched = true;
                        self.list.filters.insert("company".into(), co.to_string());
                    }
                }
                Ok(true)
            }
            "counter_search" | "counter_scan" => {
                let form = posted(v);
                self.counter.search = form
                    .get("product_search")
                    .map(|s| s.chars().take(100).collect())
                    .unwrap_or_default();
                if event == "counter_scan"
                    && self.can_sell_at_counter()
                    && !self.counter.search.trim().is_empty()
                {
                    let client = db.get().await?;
                    if let Some(product) = self
                        .products
                        .active_by_code(&**client, scope, self.counter.search.trim())
                        .await?
                    {
                        self.flash = None;
                        self.counter
                            .add_product(product.id, product.name, product.base_unit);
                    }
                }
                Ok(true)
            }
            "counter_toggle_tax" => {
                self.counter.prices_include_tax = !self.counter.prices_include_tax;
                self.counter.recalculate();
                Ok(true)
            }
            "counter_tap_product" => {
                self.flash = None;
                let pid = text(v, "key")
                    .parse::<i64>()
                    .ok()
                    .or_else(|| text(v, "value").parse::<i64>().ok())
                    .unwrap_or(0);
                if self.can_sell_at_counter() {
                    self.counter.tap_product(pid);
                }
                Ok(true)
            }
            "counter_inc_line" | "counter_dec_line" | "counter_remove_line" => {
                let raw = if event == "counter_remove_line" {
                    text(v, "line")
                } else {
                    text(v, "key")
                };
                self.counter.edit_line(event, raw);
                Ok(true)
            }
            "counter_clear_basket" => {
                self.counter.reset_sale();
                Ok(true)
            }
            "counter_quick_cash" => {
                self.counter.cash_received = text(v, "key").to_owned();
                self.counter.payment_open = true;
                Ok(true)
            }
            "counter_draft" => {
                let form = posted(v);
                self.counter.edit_fields(&form);
                if let Some(r) = form.get("reference") {
                    self.counter.reference = r.clone();
                }
                if let Some(cs) = form.get("customer_search") {
                    self.counter.customer_search = cs.chars().take(100).collect();
                    if !self.counter.customer_search.is_empty() {
                        self.counter.customer_open = true;
                    }
                }
                if let Some(cr) = form.get("cash_received") {
                    self.counter.cash_received = plain_amount(cr);
                }
                if let Some(fm) = form.get("first_method") {
                    self.counter.first_method = fm.clone();
                }
                if let Some(sm) = form.get("split_method") {
                    self.counter.split_method = sm.clone();
                }
                if let Some(sa) = form.get("split_amount") {
                    self.counter.split_amount = plain_amount(sa);
                }
                if let Some(pr) = form.get("payment_ref") {
                    self.counter.payment_ref = pr.clone();
                }
                self.counter.recalculate();
                Ok(true)
            }
            "counter_pick_customer" => {
                let raw = text(v, "record");
                if let Some((kind, id_str)) = raw.split_once(':') {
                    if matches!(kind, "company" | "person") {
                        if let Ok(id) = id_str.parse::<i64>() {
                            if id > 0 {
                                let client = db.get().await?;
                                self.records
                                    .check(&**client, scope, kind, id_str)
                                    .await?
                                    .map_err(|_| Error::Forbidden)?;
                                let party = if kind == "company" {
                                    PartyId::Organisation(
                                        OrganisationId::new(id).map_err(|_| Error::Invalid)?,
                                    )
                                } else {
                                    PartyId::Person(PersonId::new(id).map_err(|_| Error::Invalid)?)
                                };
                                let identity =
                                    self.parties.party_identity(&**client, scope, party).await?;
                                self.counter.customer = Some(format!("{kind}:{id}"));
                                self.counter.customer_kind = identity.record_kind().to_owned();
                                self.counter.customer_code = identity.code;
                                self.counter.customer_name = identity.name;
                                self.counter.customer_search.clear();
                                self.counter.customer_open = true;
                            }
                        }
                    }
                }
                Ok(true)
            }
            "counter_clear_customer" => {
                self.counter.customer = None;
                self.counter.customer_kind.clear();
                self.counter.customer_code.clear();
                self.counter.customer_name.clear();
                self.counter.customer_search.clear();
                Ok(true)
            }
            "counter_pay" => {
                if text(v, "version") != self.counter.payment_version() {
                    self.flash = Some((
                        StatusKind::Error,
                        "Check the updated basket before paying.".into(),
                    ));
                } else {
                    self.submit_counter_pay(db, scope, credential, text(v, "key"))
                        .await?;
                }
                Ok(true)
            }
            "ask_counter_undo" => {
                self.counter.confirming_undo = self
                    .undo_target()
                    .filter(|(company, id, _)| text(v, "sale") == format!("{company}:{id}"))
                    .map(|(_, id, _)| id);
                if self.counter.confirming_undo.is_none() {
                    self.flash = Some((StatusKind::Error, UNDO_ELSEWHERE.into()));
                }
                Ok(true)
            }
            "cancel_counter_undo" => {
                self.counter.confirming_undo = None;
                Ok(true)
            }
            "counter_undo" | "undo_counter_sale" => {
                self.submit_counter_undo(db, scope, credential, event, v)
                    .await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn submit_counter_pay(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        mode: &str,
    ) -> Result<()> {
        let Some(company) = self.counter.company_id else {
            self.flash = Some((StatusKind::Error, "Choose a selling company.".into()));
            return Ok(());
        };
        if self.counter.basket.is_empty() {
            self.flash = Some((
                StatusKind::Error,
                "Tap a product before completing a sale.".into(),
            ));
            return Ok(());
        }
        let (lines, expected_lines) = match self.counter.sale_lines() {
            Ok(lines) => lines,
            Err(message) => {
                self.flash = Some((StatusKind::Error, message));
                return Ok(());
            }
        };

        let pay_ref = {
            let trimmed = self.counter.payment_ref.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let cash_handed = {
            let trimmed = self.counter.cash_received.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        };
        let first_method = self.counter.first_method.trim();
        let second_method = self.counter.split_method.trim();
        let second_amt = self.counter.split_amount.trim();

        let refusal = if mode == "split" {
            if self.counter.duplicate_cash() {
                Some("Choose Card or QR for one payment, or use Cash for the whole sale.")
            } else if second_method.is_empty() || second_amt.is_empty() {
                Some("Choose a second payment method and enter the second amount, or use Cash, Card, or QR.")
            } else if first_method != "cash" && second_method != "cash" && cash_handed.is_some() {
                Some("Clear Cash received when neither payment is cash.")
            } else {
                None
            }
        } else if !second_method.is_empty() || !second_amt.is_empty() {
            Some("Clear the second payment fields before paying with a single method, or tap Complete sale.")
        } else if matches!(mode, "card" | "qr") && cash_handed.is_some() {
            Some("Clear Cash received before paying by card or QR, or use a split payment.")
        } else {
            None
        };
        if let Some(message) = refusal {
            self.counter.payment_open = true;
            self.flash = Some((StatusKind::Error, message.into()));
            return Ok(());
        }

        let total = self.counter.total;
        let tenders = if mode == "split" {
            let second_dec = Decimal::from_str(second_amt)
                .ok()
                .and_then(|amount| Places::new(self.counter.places).check(amount).ok())
                .filter(|amount| *amount > Decimal::ZERO && *amount < total);
            let Some(second_dec) = second_dec else {
                self.counter.payment_open = true;
                self.flash = Some((
                    StatusKind::Error,
                    "Enter a second amount above zero and below the sale total.".into(),
                ));
                return Ok(());
            };
            let mut first = json!({
                "method": first_method,
                "amount": (total - second_dec).to_string(),
            });
            let mut second = json!({
                "method": second_method,
                "amount": second_dec.to_string(),
            });
            if let Some(ref handed) = cash_handed {
                if first_method == "cash" {
                    first["tendered_amount"] = json!(handed);
                } else {
                    second["tendered_amount"] = json!(handed);
                }
            }
            if let Some(ref r) = pay_ref {
                if second_method == "cash" && first_method != "cash" {
                    first["reference"] = json!(r);
                } else {
                    second["reference"] = json!(r);
                }
            }
            vec![first, second]
        } else {
            let method = match mode {
                "card" => "card",
                "qr" => "qr",
                _ => "cash",
            };
            let mut single = json!({ "method": method, "amount": total.to_string() });
            if let Some(ref handed) = cash_handed {
                single["tendered_amount"] = json!(handed);
            }
            if let Some(ref r) = pay_ref {
                single["reference"] = json!(r);
            }
            vec![single]
        };

        let mut input = json!({
            "company_id": company,
            "currency_code": self.counter.currency_code,
            "prices_include_tax": self.counter.prices_include_tax,
            "lines": lines,
            "expected_lines": expected_lines,
            "tenders": tenders,
        });
        if !self.counter.customer_kind.is_empty() && !self.counter.customer_code.is_empty() {
            input["customer_kind"] = json!(self.counter.customer_kind);
            input["customer_code"] = json!(self.counter.customer_code);
        } else {
            input["expected_walk_in"] = json!(self
                .counter
                .walk_in_customer
                .as_ref()
                .map(|(kind, id)| json!({"kind": kind, "id": id})));
        }
        if !self.counter.reference.trim().is_empty() {
            input["reference"] = json!(self.counter.reference.trim());
        }

        let call = Call {
            scope,
            credential,
            service: PAGES,
            event: "counter_pay",
            contract: "commerce.sales.counter_sale.post",
        };
        match self.contracts.submit(db, &call, input).await {
            Ok(out) => {
                let payload = out.get("result").unwrap_or(&out);
                let order_id = payload["id"].as_i64().unwrap_or(0);
                let order_number = text(payload, "number").to_owned();
                let facts = &payload["order"]["facts"];
                let curr = text(facts, "currency_code");
                let total_dec =
                    Decimal::from_str(text(facts, "total")).unwrap_or(self.counter.total);
                let total_label = format!(
                    "{} {curr}",
                    bilibi_locale::money(total_dec, self.counter.places)
                );
                let payment_label = text(facts, "payment_summary").to_owned();
                let change_label = Decimal::from_str(text(payload, "change_due"))
                    .ok()
                    .filter(|c| *c > Decimal::ZERO)
                    .map(|c| format!("{} {curr}", bilibi_locale::money(c, self.counter.places)))
                    .unwrap_or_default();
                let receipt_url = {
                    let r = text(payload, "receipt_url");
                    if r.is_empty() {
                        format!("/commerce/sales-orders/{order_id}/receipt.pdf")
                    } else {
                        r.to_owned()
                    }
                };
                self.counter.last_sale = Some(LastCounterSale {
                    company_id: company,
                    order_id,
                    order_number,
                    total_label,
                    payment_label,
                    change_label,
                    receipt_url,
                    undone_return_id: None,
                    undone_return_number: String::new(),
                });
                self.counter.reset_sale();
                self.flash = None;
            }
            Err(err) => {
                if matches!(&err, bilibi_agent_api::Error::InvalidInput(f) if f.contains_key("tenders"))
                {
                    self.counter.payment_open = true;
                }
                self.flash = Some((StatusKind::Error, contract_error_message(&err)));
            }
        }
        Ok(())
    }

    pub(super) fn undo_target(&self) -> Option<(i64, i64, &'static str)> {
        if self.counter.is_active(self.kind, self.id) {
            let sale = self.counter.last_sale.as_ref()?;
            return sale.undone_return_id.is_none().then_some((
                sale.company_id,
                sale.order_id,
                "counter_undo",
            ));
        }
        let order = self.record.as_ref()?;
        (order.kind == "order" && order.is_counter_order() && order.undone_return_id.is_none())
            .then_some((order.company_id, order.id, "undo_counter_sale"))
    }

    async fn submit_counter_undo(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        v: &Value,
    ) -> Result<()> {
        // A supervisor's dialog was opened for one named sale; a seller's form names it itself.
        let confirmed = self.counter.confirming_undo.take();
        let Some((company, id, expected)) = self.undo_target().filter(|(company, id, expected)| {
            event == *expected
                && (confirmed == Some(*id) || text(v, "sale") == format!("{company}:{id}"))
        }) else {
            self.flash = Some((StatusKind::Error, UNDO_ELSEWHERE.into()));
            return Ok(());
        };
        if confirmed != Some(id) {
            use crate::operations::counter_undo::{offer, Offer};
            let client = db.get().await?;
            if matches!(
                offer(&**client, scope, company, id).await,
                Offer::Supervisor
            ) {
                self.flash = Some((StatusKind::Error, UNDO_ELSEWHERE.into()));
                return Ok(());
            }
        }
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event: expected,
            contract: crate::operations::counter_undo::OPERATION_KEY,
        };
        let input = json!({
            "company_id": company,
            "id": id,
            "reason": text(v, "form[undo_reason]"),
        });
        match self.contracts.submit(db, &call, input).await {
            Ok(out) => {
                let payload = out.get("result").unwrap_or(&out);
                let ret_id = payload["return"]["id"].as_i64();
                let ret_num = text(&payload["return"], "number").to_owned();
                if let Some(stored) = self
                    .counter
                    .last_sale
                    .as_mut()
                    .filter(|sale| sale.order_id == id)
                {
                    stored.undone_return_id = ret_id;
                    stored.undone_return_number = ret_num;
                }
                let currency = {
                    let code = text(payload, "currency_code");
                    if code.is_empty() {
                        text(&payload["return"]["record"]["facts"], "currency_code")
                    } else {
                        code
                    }
                };
                self.flash = Some((
                    StatusKind::Success,
                    crate::operations::counter_undo::refund_instruction(
                        &payload["original_tenders"],
                        currency,
                    ),
                ));
            }
            Err(err) => {
                self.flash = Some((StatusKind::Error, contract_error_message(&err)));
            }
        }
        Ok(())
    }
}

impl CounterState {
    fn sale_lines(&self) -> std::result::Result<(Vec<Value>, Vec<Value>), String> {
        self.basket
            .iter()
            .map(|item| {
                let quantity = item
                    .parsed_quantity()
                    .ok_or_else(|| format!("Enter a valid quantity for {}.", item.name))?;
                let price = item
                    .parsed_price()
                    .ok_or_else(|| format!("Enter a valid price for {}.", item.name))?;
                let mut line =
                    json!({"product_id": item.product_id, "quantity": quantity.to_string()});
                if item.price_overridden {
                    line["unit_price"] = json!(price.to_string());
                }
                let expected = json!({
                    "product_id": item.product_id,
                    "quantity": quantity.to_string(),
                    "unit_price": price.to_string(),
                    "tax_code": item.tax_code,
                    "tax_rate": item.tax_rate.to_string(),
                });
                Ok((line, expected))
            })
            .collect()
    }

    fn tap_product(&mut self, pid: i64) {
        let found = self
            .shelf
            .iter()
            .find(|p| p.id == pid)
            .map(|p| (p.name.clone(), p.unit.clone()))
            .or_else(|| {
                self.basket
                    .iter()
                    .find(|line| line.product_id == pid)
                    .map(|line| (line.name.clone(), line.unit.clone()))
            });
        if let Some((name, unit)) = found {
            self.add_product(pid, name, unit);
        }
    }

    fn add_product(&mut self, pid: i64, name: String, unit: String) {
        self.search.clear();
        if let Some(existing) = self.basket.iter_mut().find(|item| item.product_id == pid) {
            existing.quantity += Decimal::ONE;
            existing.quantity_input = existing.quantity.normalize().to_string();
        } else {
            // load_counter resolves the actual quantity price and tax before rendering.
            self.basket.push(BasketItem {
                key: uuid::Uuid::new_v4().simple().to_string(),
                product_id: pid,
                name,
                unit,
                quantity: Decimal::ONE,
                quantity_input: "1".into(),
                unit_price: None,
                price_overridden: false,
                price_input: String::new(),
                tax_code: None,
                tax_rate: Decimal::ZERO,
                net: Decimal::ZERO,
                tax: Decimal::ZERO,
                total: Decimal::ZERO,
            });
        }
    }

    fn edit_line(&mut self, event: &str, key: &str) {
        if let Some(idx) = self.basket.iter().position(|line| line.key == key) {
            if event == "counter_remove_line" {
                self.basket.remove(idx);
            } else if event == "counter_inc_line" {
                let item = &mut self.basket[idx];
                item.quantity += Decimal::ONE;
                item.quantity_input = item.quantity.normalize().to_string();
            } else {
                let item = &mut self.basket[idx];
                if item.quantity > Decimal::ONE {
                    item.quantity -= Decimal::ONE;
                    item.quantity_input = item.quantity.normalize().to_string();
                } else {
                    self.basket.remove(idx);
                }
            }
            if self.basket.is_empty() {
                self.reset_sale();
            } else {
                self.recalculate();
            }
        }
    }

    fn edit_fields(&mut self, form: &std::collections::HashMap<String, String>) {
        for item in &mut self.basket {
            let key = &item.key;
            if let Some(q_raw) = form.get(&format!("qty_{key}")) {
                item.quantity_input = q_raw.clone();
                if let Some(q) = item.parsed_quantity() {
                    item.quantity = q;
                }
            }
            if let Some(p_raw) = form.get(&format!("price_{key}")) {
                if plain_amount(p_raw) != plain_amount(&item.price_input) {
                    item.price_overridden = true;
                }
                item.price_input = p_raw.clone();
                item.unit_price = item.parsed_price();
            }
        }
    }
}
