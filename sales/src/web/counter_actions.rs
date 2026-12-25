//! Browser events and 1-tap post/undo submission for the Sales orders Counter tab.
use super::{
    contract_error_message,
    counter::{BasketItem, LastCounterSale, RestorableLine},
    documents::DocState,
    posted,
};
use crate::{contributions::PAGES, prepare::text};
use bilibi_agent_api::page::Call;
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
                        self.counter.basket.clear();
                        self.counter.tax_loaded_company = None;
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
                if pid <= 0 {
                    return Ok(true);
                }
                if let Some(existing) = self
                    .counter
                    .basket
                    .iter_mut()
                    .find(|item| item.product_id == pid)
                {
                    existing.quantity += Decimal::ONE;
                    existing.quantity_input = existing.quantity.normalize().to_string();
                } else if let Some(prod) = self.counter.shelf.iter().find(|p| p.id == pid) {
                    let mut item = BasketItem {
                        product_id: prod.id,
                        name: prod.name.clone(),
                        unit: prod.unit.clone(),
                        quantity: Decimal::ONE,
                        quantity_input: "1".into(),
                        unit_price: None,
                        price_overridden: false,
                        price_input: String::new(),
                        tax_code: prod.default_tax_code.clone(),
                        tax_rate: prod.tax_rate,
                        net: Decimal::ZERO,
                        tax: Decimal::ZERO,
                        total: Decimal::ZERO,
                    };
                    item.set_price(prod.unit_price, self.counter.places);
                    self.counter.basket.push(item);
                }
                self.counter.recalculate();
                Ok(true)
            }
            "counter_inc_line" | "counter_dec_line" | "counter_remove_line" => {
                let raw = if event == "counter_remove_line" {
                    text(v, "line")
                } else {
                    text(v, "key")
                };
                if let Ok(idx) = raw.parse::<usize>() {
                    if idx < self.counter.basket.len() {
                        if event == "counter_remove_line" {
                            self.counter.basket.remove(idx);
                        } else if event == "counter_inc_line" {
                            let item = &mut self.counter.basket[idx];
                            item.quantity += Decimal::ONE;
                            item.quantity_input = item.quantity.normalize().to_string();
                        } else {
                            let item = &mut self.counter.basket[idx];
                            if item.quantity > Decimal::ONE {
                                item.quantity -= Decimal::ONE;
                                item.quantity_input = item.quantity.normalize().to_string();
                            } else {
                                self.counter.basket.remove(idx);
                            }
                        }
                        self.counter.recalculate();
                    }
                }
                Ok(true)
            }
            "counter_clear_basket" => {
                self.counter.basket.clear();
                self.counter.cash_received.clear();
                self.counter.first_method = "cash".into();
                self.counter.split_method.clear();
                self.counter.split_amount.clear();
                self.counter.payment_ref.clear();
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
                for (i, item) in self.counter.basket.iter_mut().enumerate() {
                    if let Some(q_raw) = form.get(&format!("qty_{i}")) {
                        item.quantity_input = q_raw.clone();
                        if let Ok(q) = Decimal::from_str(q_raw.trim()) {
                            if q > Decimal::ZERO && q.scale() <= 4 {
                                item.quantity = q;
                            }
                        }
                    }
                    if let Some(p_raw) = form.get(&format!("price_{i}")) {
                        let cleaned = p_raw.trim().replace(',', "");
                        if cleaned != item.price_input.trim().replace(',', "") {
                            item.price_overridden = true;
                            if cleaned.is_empty() {
                                item.unit_price = None;
                            } else if let Ok(p) = Decimal::from_str(&cleaned) {
                                if p >= Decimal::ZERO && p.scale() <= 4 {
                                    item.unit_price = Some(p);
                                }
                            }
                        }
                        item.price_input = p_raw.clone();
                    }
                }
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
        if let Some(item) = self
            .counter
            .basket
            .iter()
            .find(|item| item.unit_price.is_none() || item.price_input.trim().is_empty())
        {
            self.flash = Some((
                StatusKind::Error,
                format!(
                    "Enter a price for {} before completing the sale.",
                    item.name
                ),
            ));
            return Ok(());
        }
        let lines: Vec<Value> = self
            .counter
            .basket
            .iter()
            .map(|item| {
                let mut l = json!({
                    "product_id": item.product_id,
                    "quantity": item.quantity_input.trim(),
                    "price_includes_tax": self.counter.prices_include_tax,
                });
                if item.price_overridden {
                    l["unit_price"] = json!(item.price_input.trim().replace(',', ""));
                }
                if let Some(ref code) = item.tax_code {
                    l["tax_code"] = json!(code);
                }
                l
            })
            .collect();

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
            if second_method.is_empty() || second_amt.is_empty() {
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

        let tenders = if mode == "split" {
            let mut first = json!({ "method": first_method });
            let mut second = json!({
                "method": second_method,
                "amount": second_amt,
            });
            if let Some(ref handed) = cash_handed {
                if first_method == "cash" {
                    first["tendered_amount"] = json!(handed);
                } else {
                    second["tendered_amount"] = json!(handed);
                }
            }
            if let Some(ref r) = pay_ref {
                second["reference"] = json!(r);
            }
            vec![first, second]
        } else {
            let method = match mode {
                "card" => "card",
                "qr" => "qr",
                _ => "cash",
            };
            let mut single = json!({ "method": method });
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
            "tenders": tenders,
        });
        if !self.counter.customer_kind.is_empty() && !self.counter.customer_code.is_empty() {
            input["customer_kind"] = json!(self.counter.customer_kind);
            input["customer_code"] = json!(self.counter.customer_code);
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
                let restorable: Vec<RestorableLine> = self
                    .counter
                    .basket
                    .iter()
                    .enumerate()
                    .map(|(i, b)| RestorableLine {
                        product_id: b.product_id,
                        name: b.name.clone(),
                        unit: b.unit.clone(),
                        quantity: b.quantity,
                        unit_price: Decimal::from_str(text(&facts["lines"][i], "unit_price")).ok(),
                        price_overridden: b.price_overridden,
                        tax_code: b.tax_code.clone(),
                        tax_rate: b.tax_rate,
                    })
                    .collect();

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
                    lines: restorable,
                });
                self.counter.basket.clear();
                self.counter.cash_received.clear();
                self.counter.first_method = "cash".into();
                self.counter.split_method.clear();
                self.counter.split_amount.clear();
                self.counter.payment_ref.clear();
                self.counter.reference.clear();
                self.counter.customer = None;
                self.counter.customer_kind.clear();
                self.counter.customer_code.clear();
                self.counter.customer_name.clear();
                self.counter.customer_search.clear();
                self.counter.payment_open = false;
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
                if self.counter.basket.is_empty() {
                    self.counter.basket = last
                        .lines
                        .iter()
                        .map(|l| {
                            let mut item = BasketItem {
                                product_id: l.product_id,
                                name: l.name.clone(),
                                unit: l.unit.clone(),
                                quantity: l.quantity,
                                quantity_input: l.quantity.normalize().to_string(),
                                unit_price: None,
                                price_overridden: l.price_overridden,
                                price_input: String::new(),
                                tax_code: l.tax_code.clone(),
                                tax_rate: l.tax_rate,
                                net: Decimal::ZERO,
                                tax: Decimal::ZERO,
                                total: Decimal::ZERO,
                            };
                            item.set_price(l.unit_price, self.counter.places);
                            item
                        })
                        .collect();
                    self.counter.recalculate();
                }
                self.flash = None;
            }
            Err(err) => {
                self.flash = Some((StatusKind::Error, contract_error_message(&err)));
            }
        }
        Ok(())
    }
}
