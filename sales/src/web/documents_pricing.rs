//! Automatic line unit-price tracking on new documents and re-pricing on saved
//! draft quotations and sales orders.
use super::documents::DocState;
use crate::{catalog, line_patch::copy_existing_line, prepare::text, Record};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    str::FromStr,
};

#[derive(Default)]
pub(super) struct LinePriceState {
    overrides: HashSet<usize>,
}

impl LinePriceState {
    pub(super) fn clear(&mut self) {
        self.overrides.clear();
    }

    pub(super) fn reset_line(&mut self, index: usize) {
        self.overrides.remove(&index);
    }

    pub(super) fn is_overridden(&self, index: usize) -> bool {
        self.overrides.contains(&index)
    }

    pub(super) fn reconcile_posted(
        &mut self,
        line_count: usize,
        previous: &HashMap<String, String>,
        next: &mut HashMap<String, String>,
    ) {
        for i in 0..line_count {
            let key = format!("line_{i}_unit_price");
            let baseline = next.remove(&format!("{key}_baseline"));
            let Some(value) = next.get_mut(&key) else {
                continue;
            };
            if value.trim().is_empty() {
                self.overrides.remove(&i);
            } else {
                let reference = baseline
                    .as_deref()
                    .or_else(|| previous.get(&key).map(String::as_str));
                if reference != Some(value.as_str()) {
                    self.overrides.insert(i);
                } else if !self.overrides.contains(&i) {
                    match previous.get(&key) {
                        Some(current) => *value = current.clone(),
                        None => value.clear(),
                    }
                }
            }
        }
    }

    pub(super) fn baselines<'a>(
        &self,
        form: &'a HashMap<String, String>,
        kind: &str,
        line_count: usize,
    ) -> Vec<&'a str> {
        if !matches!(kind, "quotation" | "order") {
            return Vec::new();
        }
        (0..line_count)
            .map(|i| {
                form.get(&format!("line_{i}_unit_price"))
                    .map_or("", String::as_str)
            })
            .collect()
    }
}

pub(super) fn prices_changed(submitted: &[Value], saved_output: &Value) -> bool {
    let saved = saved_output
        .pointer("/result/record/facts/lines")
        .or_else(|| saved_output.pointer("/record/facts/lines"))
        .and_then(Value::as_array);
    let Some(saved) = saved else {
        return false;
    };
    if saved.len() != submitted.len() {
        return true;
    }
    submitted.iter().zip(saved.iter()).any(|(before, after)| {
        let old = Decimal::from_str(text(before, "unit_price")).ok();
        let new = Decimal::from_str(text(after, "unit_price")).ok();
        old != new
    })
}

struct CatalogPriceQuery<'a> {
    company: i64,
    customer_kind: Option<&'a str>,
    customer_id: Option<i64>,
    product_id: i64,
    currency: &'a str,
    quantity: Decimal,
    price_on: &'a str,
}

impl DocState {
    pub(super) fn line_price_baselines(&self) -> Vec<&str> {
        self.line_prices
            .baselines(&self.form, self.kind, self.line_count)
    }

    pub(super) fn lines_card_id(&self) -> String {
        if self.grid_generation == 0 {
            "commerce-lines".into()
        } else {
            format!("commerce-lines-{}", self.grid_generation)
        }
    }

    async fn draft_customer_id(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        record: &Record,
    ) -> Result<(Option<String>, Option<i64>)> {
        let kind = text(&record.facts, "customer_kind");
        if kind.is_empty() {
            return Ok((None, None));
        }
        if let Some(id) = record.facts["customer_id"].as_i64().filter(|id| *id > 0) {
            return Ok((Some(kind.to_owned()), Some(id)));
        }
        let code = text(&record.facts, "customer_code");
        if code.is_empty() {
            return Ok((Some(kind.to_owned()), None));
        }
        let id = self
            .parties
            .parties_by_codes(client, scope, &[code.to_owned()])
            .await?
            .into_iter()
            .find(|i| i.record_kind() == kind)
            .map(|i| i.record_id());
        Ok((Some(kind.to_owned()), id))
    }

    async fn matches_catalog_price(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        query: &CatalogPriceQuery<'_>,
        stored_price: Decimal,
    ) -> Result<bool> {
        if query.currency.is_empty()
            || query.quantity <= Decimal::ZERO
            || query.price_on.parse::<jiff::civil::Date>().is_err()
        {
            return Ok(false);
        }
        let resolved = catalog::resolve_unit_price(
            client,
            scope,
            query.company,
            query.customer_kind,
            query.customer_id,
            query.product_id,
            query.currency,
            query.quantity,
            query.price_on,
            &self.products,
        )
        .await
        .map_err(|_| Error::Internal)?;
        Ok(resolved.is_some_and(|price| price == stored_price))
    }

    /// Rebuilds the saved draft's lines for an inline customer, currency or
    /// pricing-date change, clearing `unit_price` on product lines whose stored
    /// price still matches the previous catalog price so `update` resolves the
    /// new price. Manually entered prices stay untouched.
    pub(super) async fn reprice_header_lines(
        &self,
        db: &mut Db,
        scope: &Scope,
        record: &Record,
        always_send_lines: bool,
    ) -> Result<Option<Vec<Value>>> {
        let Some(existing) = record.facts["lines"].as_array().filter(|l| !l.is_empty()) else {
            return Ok(None);
        };
        let client = db.get().await?;
        let (customer_kind, customer_id) = self.draft_customer_id(&**client, scope, record).await?;
        let currency = text(&record.facts, "currency_code");
        let price_on = text(&record.facts, "price_on");
        let mut lines = Vec::with_capacity(existing.len());
        let mut any_repriced = false;
        for line in existing {
            let mut copy = copy_existing_line(line);
            if let Some(pid) = line["product_id"].as_i64().filter(|id| *id > 0) {
                let qty = Decimal::from_str(text(line, "quantity")).ok();
                let stored = Decimal::from_str(text(line, "unit_price")).ok();
                if let (Some(qty), Some(stored)) = (qty, stored) {
                    let query = CatalogPriceQuery {
                        company: record.company_id,
                        customer_kind: customer_kind.as_deref(),
                        customer_id,
                        product_id: pid,
                        currency,
                        quantity: qty,
                        price_on,
                    };
                    if self
                        .matches_catalog_price(&**client, scope, &query, stored)
                        .await?
                    {
                        copy["unit_price"] = json!("");
                        any_repriced = true;
                    }
                }
            }
            lines.push(copy);
        }
        if any_repriced || always_send_lines {
            Ok(Some(lines))
        } else {
            Ok(None)
        }
    }

    /// Clears `unit_price` on submitted worksheet product rows whose quantity
    /// changed while the price stayed at the previous catalog price, so
    /// `update` resolves the matching quantity tier.
    pub(super) async fn reprice_grid_lines(
        &self,
        db: &mut Db,
        scope: &Scope,
        record: &Record,
        submitted: &[Value],
    ) -> Result<Vec<Value>> {
        let mut out = submitted.to_vec();
        let Some(existing) = record.facts["lines"].as_array().filter(|l| !l.is_empty()) else {
            return Ok(out);
        };
        let client = db.get().await?;
        let (customer_kind, customer_id) = self.draft_customer_id(&**client, scope, record).await?;
        let currency = text(&record.facts, "currency_code");
        let price_on = text(&record.facts, "price_on");
        for (idx, line) in out.iter_mut().enumerate() {
            let Some(pid) = line["product_id"].as_i64().filter(|id| *id > 0) else {
                continue;
            };
            let Ok(new_qty) = Decimal::from_str(text(line, "quantity")) else {
                continue;
            };
            let Ok(submitted_price) = Decimal::from_str(text(line, "unit_price")) else {
                continue;
            };
            let prev = existing
                .get(idx)
                .filter(|prev| prev["product_id"].as_i64() == Some(pid))
                .or_else(|| {
                    existing.iter().find(|prev| {
                        prev["product_id"].as_i64() == Some(pid)
                            && Decimal::from_str(text(prev, "unit_price")).ok()
                                == Some(submitted_price)
                    })
                });
            let Some(prev) = prev else {
                continue;
            };
            let (Ok(old_qty), Ok(old_price)) = (
                Decimal::from_str(text(prev, "quantity")),
                Decimal::from_str(text(prev, "unit_price")),
            ) else {
                continue;
            };
            if new_qty == old_qty || submitted_price != old_price {
                continue;
            }
            let query = CatalogPriceQuery {
                company: record.company_id,
                customer_kind: customer_kind.as_deref(),
                customer_id,
                product_id: pid,
                currency,
                quantity: old_qty,
                price_on,
            };
            if self
                .matches_catalog_price(&**client, scope, &query, old_price)
                .await?
            {
                line["unit_price"] = json!("");
            }
        }
        Ok(out)
    }
}
