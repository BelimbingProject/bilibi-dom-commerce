//! Browser events and 1-tap post/undo submission for the Sales orders Counter tab.
use super::{
    contract_error_message,
    counter::{BasketItem, CounterState, LastCounterSale},
    documents::DocState,
    posted,
};
use crate::{contributions::PAGES, counter_sale, counter_tenders, prepare::text};
use bilibi_agent_api::page::Call;
use bilibi_currency::Places;
use bilibi_database::{Db, Error, Result};
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_tenancy::Scope;
use bilibi_ui::StatusKind;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::str::FromStr;

impl DocState {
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
            "counter_search" => {
                let form = posted(v);
                self.counter.search = form
                    .get("product_search")
                    .map(|s| s.chars().take(100).collect())
                    .unwrap_or_default();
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
                self.counter.tap_product(pid);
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
                self.counter.basket.clear();
                self.counter.reset_payment_fields();
                self.counter.recalculate();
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
                    self.counter.cash_received = cr.replace(',', "");
                }
                if let Some(fm) = form.get("first_method") {
                    self.counter.first_method = fm.clone();
                }
                if let Some(sm) = form.get("split_method") {
                    self.counter.split_method = sm.clone();
                }
                if let Some(sa) = form.get("split_amount") {
                    self.counter.split_amount = sa.replace(',', "");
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
                self.submit_counter_pay(db, scope, credential, text(v, "key"))
                    .await?;
                Ok(true)
            }
            "counter_undo" => {
                self.submit_counter_undo(db, scope, credential).await?;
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
        let mut input = match self.counter.sale_input(company) {
            Ok(input) => input,
            Err(message) => {
                self.flash = Some((StatusKind::Error, message));
                return Ok(());
            }
        };
        let review = {
            let client = db.get().await?;
            counter_sale::preview_order(&**client, scope, company, &input).await
        };
        let review = match review {
            Ok(review) => review,
            Err(err) => {
                self.flash = Some((StatusKind::Error, contract_error_message(&err)));
                return Ok(());
            }
        };
        if self.counter.apply_prices(&review["facts"])? {
            self.counter.payment_open = true;
            self.flash = Some((
                StatusKind::Error,
                "Prices or tax changed. Review the updated basket before paying.".into(),
            ));
            return Ok(());
        }
        let (tenders, _) = match self.counter.payment(mode) {
            Ok(payment) => payment,
            Err(message) => {
                self.counter.payment_open = true;
                self.flash = Some((StatusKind::Error, message));
                return Ok(());
            }
        };

        input["tenders"] = json!(tenders);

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
                self.counter.basket.clear();
                self.counter.reset_payment_fields();
                self.counter.reference.clear();
                self.counter.customer = None;
                self.counter.customer_kind.clear();
                self.counter.customer_code.clear();
                self.counter.customer_name.clear();
                self.counter.customer_search.clear();
                self.counter.customer_open = false;
                self.counter.recalculate();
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

    async fn submit_counter_undo(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
    ) -> Result<()> {
        let Some(last) = self.counter.last_sale.clone() else {
            return Ok(());
        };
        if last.undone_return_id.is_some() {
            return Ok(());
        }
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event: "counter_undo",
            contract: crate::counter_undo::OPERATION_KEY,
        };
        let input = json!({
            "company_id": last.company_id,
            "id": last.order_id,
        });
        match self.contracts.submit(db, &call, input).await {
            Ok(out) => {
                let payload = out.get("result").unwrap_or(&out);
                let ret_id = payload["return"]["id"].as_i64();
                let ret_num = text(&payload["return"], "number").to_owned();
                if let Some(ref mut stored) = self.counter.last_sale {
                    stored.undone_return_id = ret_id;
                    stored.undone_return_number = ret_num;
                }
                self.flash = Some((
                    StatusKind::Success,
                    crate::counter_undo::refund_instruction(&payload["original_tenders"]).into(),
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
    pub(super) fn sale_input(&self, company: i64) -> std::result::Result<Value, String> {
        let mut input = json!({
            "company_id": company,
            "currency_code": self.currency_code,
            "prices_include_tax": self.prices_include_tax,
            "lines": self.sale_lines()?,
        });
        if !self.customer_kind.is_empty() && !self.customer_code.is_empty() {
            input["customer_kind"] = json!(self.customer_kind);
            input["customer_code"] = json!(self.customer_code);
        }
        if !self.reference.trim().is_empty() {
            input["reference"] = json!(self.reference.trim());
        }
        Ok(input)
    }

    fn sale_lines(&self) -> std::result::Result<Vec<Value>, String> {
        self.basket
            .iter()
            .map(|item| {
                let quantity = item.quantity().ok_or_else(|| {
                    format!(
                        "Enter a valid quantity for {} before completing the sale.",
                        item.name
                    )
                })?;
                let mut line = json!({
                    "product_id": item.product_id,
                    "quantity": quantity.normalize().to_string(),
                });
                if item.price_overridden {
                    let price = item.unit_price(self.places).ok_or_else(|| {
                        format!(
                            "Enter a valid price for {} before completing the sale.",
                            item.name
                        )
                    })?;
                    line["unit_price"] = json!(price.normalize().to_string());
                }
                Ok(line)
            })
            .collect()
    }

    fn payment(&self, mode: &str) -> std::result::Result<(Vec<Value>, Decimal), String> {
        let payment_ref = self.payment_ref.trim();
        let cash_received = self.cash_received.trim();
        let has_cash_received = !cash_received.is_empty();
        let split_method = self.split_method.trim();
        let split_amount = self.split_amount.trim();
        let places = Places::new(self.places);
        let tenders = if mode == "split" {
            if split_method.is_empty() || split_amount.is_empty() {
                return Err("Choose a second payment method and enter the second amount, or use Cash, Card, or QR.".into());
            }
            let first_method = counter_tenders::parse_method(&self.first_method)
                .map_err(|err| contract_error_message(&err))?;
            let second_method = counter_tenders::parse_method(split_method)
                .map_err(|err| contract_error_message(&err))?;
            if first_method != "cash" && second_method != "cash" && has_cash_received {
                return Err("Clear Cash received when neither payment is cash.".into());
            }

            let mut second = json!({ "method": second_method, "amount": split_amount });
            let second_amount = counter_tenders::parse_optional_money(&second, "amount", places)
                .map_err(|err| contract_error_message(&err))?
                .filter(|amount| *amount > Decimal::ZERO && *amount < self.total)
                .ok_or_else(|| {
                    "Enter a second amount above zero and below the sale total.".to_owned()
                })?;
            let mut first = json!({
                "method": first_method,
                "amount": (self.total - second_amount).to_string(),
            });
            if has_cash_received {
                let cash = if first_method == "cash" {
                    &mut first
                } else {
                    &mut second
                };
                cash["tendered_amount"] = json!(cash_received);
            }
            if !payment_ref.is_empty() {
                let referenced = if second_method == "cash" && first_method != "cash" {
                    &mut first
                } else {
                    &mut second
                };
                referenced["reference"] = json!(payment_ref);
            }
            vec![first, second]
        } else {
            if !split_method.is_empty() || !split_amount.is_empty() {
                return Err("Clear the second payment fields before paying with a single method, or tap Complete sale.".into());
            }
            let method = match mode {
                "cash" | "card" | "qr" => mode,
                _ => return Err("Choose Cash, Card, QR, or Complete sale.".into()),
            };
            if method != "cash" && has_cash_received {
                return Err(
                    "Clear Cash received before paying by card or QR, or use a split payment."
                        .into(),
                );
            }
            let mut single = json!({ "method": method, "amount": self.total.to_string() });
            if has_cash_received {
                single["tendered_amount"] = json!(cash_received);
            }
            if !payment_ref.is_empty() {
                single["reference"] = json!(payment_ref);
            }
            vec![single]
        };
        let resolved =
            counter_tenders::resolve_list(&tenders, self.total, &self.currency_code, places)
                .map_err(|err| contract_error_message(&err))?;
        Ok((tenders, resolved.change_due))
    }

    pub(super) fn change_preview(&self) -> Option<Decimal> {
        if self.cash_received.trim().is_empty() || self.basket.is_empty() {
            return None;
        }
        self.sale_lines().ok()?;
        if self
            .basket
            .iter()
            .any(|item| item.unit_price(self.places).is_none())
        {
            return None;
        }
        let mode = if self.split_method.trim().is_empty() && self.split_amount.trim().is_empty() {
            "cash"
        } else {
            "split"
        };
        self.payment(mode).ok().map(|(_, change)| change)
    }

    fn tap_product(&mut self, pid: i64) {
        if pid <= 0 {
            return;
        }
        if let Some(existing) = self.basket.iter_mut().find(|item| item.product_id == pid) {
            existing.increment();
        } else if let Some(prod) = self.shelf.iter().find(|p| p.id == pid) {
            let mut item = BasketItem {
                key: uuid::Uuid::new_v4().simple().to_string(),
                product_id: prod.id,
                name: prod.name.clone(),
                unit: prod.unit.clone(),
                quantity_input: "1".into(),
                price_overridden: false,
                price_input: String::new(),
                tax_code: prod.default_tax_code.clone(),
                tax_rate: prod.tax_rate,
                total: Decimal::ZERO,
            };
            item.set_price(prod.unit_price, self.places);
            self.basket.push(item);
        }
        self.recalculate();
    }

    fn edit_line(&mut self, event: &str, key: &str) {
        if let Some(idx) = self.basket.iter().position(|line| line.key == key) {
            if event == "counter_remove_line" {
                self.basket.remove(idx);
            } else if event == "counter_inc_line" {
                self.basket[idx].increment();
            } else if let Some(quantity) = self.basket[idx].quantity() {
                if quantity > Decimal::ONE {
                    self.basket[idx].quantity_input =
                        (quantity - Decimal::ONE).normalize().to_string();
                } else {
                    self.basket.remove(idx);
                }
            }
            if self.basket.is_empty() {
                self.reset_payment_fields();
            }
            self.recalculate();
        }
    }

    fn edit_fields(&mut self, form: &std::collections::HashMap<String, String>) {
        for item in &mut self.basket {
            let key = &item.key;
            if let Some(q_raw) = form.get(&format!("qty_{key}")) {
                item.quantity_input = q_raw.clone();
            }
            if let Some(p_raw) = form.get(&format!("price_{key}")) {
                let cleaned = p_raw.trim().replace(',', "");
                if cleaned != item.price_input.trim().replace(',', "") {
                    item.price_overridden = true;
                }
                item.price_input = p_raw.clone();
            }
        }
    }
}

#[cfg(test)]
mod tests;
