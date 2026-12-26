//! Live state and shelf/basket loading for the Sales orders Counter tab
//! (`/commerce/sales-orders?tab=counter`).
use super::{documents::DocState, render};
use crate::{
    catalog, counter_sale,
    counter_settings::{self, DEFAULT_WALK_IN_NAME},
    line, prepare,
    product_rules::{self, ProductRule},
    tax,
};
use bilibi_currency::Places;
use bilibi_database::{Db, Error, Result};
use bilibi_party_ids::OrganisationId;
use bilibi_product::ProductQuery;
use bilibi_records::Reference;
use bilibi_tenancy::Scope;
use bilibi_ui::{Html, RecordPicker};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, str::FromStr};

pub(super) struct ShelfItem {
    pub id: i64,
    pub name: String,
    pub unit: String,
    pub unit_price: Option<Decimal>,
    pub default_tax_code: Option<String>,
    pub tax_rate: Decimal,
}

#[derive(Clone)]
pub(super) struct BasketItem {
    // A fresh key for each addition, even when a removed product is tapped again.
    pub key: String,
    pub product_id: i64,
    pub name: String,
    pub unit: String,
    pub quantity_input: String,
    pub price_overridden: bool,
    pub price_input: String,
    pub tax_code: Option<String>,
    pub tax_rate: Decimal,
    pub total: Decimal,
}

impl BasketItem {
    pub(super) fn quantity(&self) -> Option<Decimal> {
        parse_quantity(&self.quantity_input)
    }

    pub(super) fn increment(&mut self) {
        if let Some(quantity) = self.quantity() {
            let next = (quantity + Decimal::ONE).normalize().to_string();
            if parse_quantity(&next).is_some() {
                self.quantity_input = next;
            }
        }
    }

    pub(super) fn unit_price(&self, places: u32) -> Option<Decimal> {
        line::unit_price(
            &json!({ "unit_price": self.price_input.replace(',', "") }),
            places,
        )
        .ok()
    }

    pub(super) fn set_price(&mut self, price: Option<Decimal>, places: u32) {
        self.price_input = price.map(|p| p.to_string()).unwrap_or_default();
        if let Some(price) = self.unit_price(places) {
            self.price_input = price.to_string();
        }
    }
}

fn parse_quantity(raw: &str) -> Option<Decimal> {
    prepare::decimal(&json!({ "quantity": raw }), "quantity", true).ok()
}

#[derive(Clone)]
pub(super) struct LastCounterSale {
    pub company_id: i64,
    pub order_id: i64,
    pub order_number: String,
    pub total_label: String,
    pub payment_label: String,
    pub change_label: String,
    pub receipt_url: String,
    pub undone_return_id: Option<i64>,
    pub undone_return_number: String,
}

pub(super) struct CounterState {
    pub tab: &'static str,
    pub company_id: Option<i64>,
    pub search: String,
    pub shelf: Vec<ShelfItem>,
    pub basket: Vec<BasketItem>,
    pub currency_code: String,
    pub places: u32,
    pub prices_include_tax: bool,
    pub tax_loaded_company: Option<i64>,
    pub company_default_tax: Option<String>,
    pub walk_in_label: String,
    pub walk_in_customer: Option<(String, i64)>,
    pub customer: Option<String>,
    pub customer_kind: String,
    pub customer_code: String,
    pub customer_name: String,
    pub customer_search: String,
    pub customer_picker: Html,
    pub reference: String,
    pub cash_received: String,
    pub first_method: String,
    pub split_method: String,
    pub split_amount: String,
    pub payment_ref: String,
    pub payment_open: bool,
    pub customer_open: bool,
    pub subtotal: Decimal,
    pub tax_total: Decimal,
    pub total: Decimal,
    pub last_sale: Option<LastCounterSale>,
}

impl CounterState {
    pub(super) fn new(query: &HashMap<String, String>) -> Self {
        let tab = if query.get("tab").map(String::as_str) == Some("counter") {
            "counter"
        } else {
            "orders"
        };
        Self {
            tab,
            company_id: None,
            search: String::new(),
            shelf: Vec::new(),
            basket: Vec::new(),
            currency_code: String::new(),
            places: 2,
            prices_include_tax: false,
            tax_loaded_company: None,
            company_default_tax: None,
            walk_in_label: DEFAULT_WALK_IN_NAME.into(),
            walk_in_customer: None,
            customer: None,
            customer_kind: String::new(),
            customer_code: String::new(),
            customer_name: String::new(),
            customer_search: String::new(),
            customer_picker: Html::EMPTY,
            reference: String::new(),
            cash_received: String::new(),
            first_method: "cash".into(),
            split_method: String::new(),
            split_amount: String::new(),
            payment_ref: String::new(),
            payment_open: false,
            customer_open: false,
            subtotal: Decimal::ZERO,
            tax_total: Decimal::ZERO,
            total: Decimal::ZERO,
            last_sale: None,
        }
    }

    pub(super) fn is_active(&self, kind: &str, id: Option<i64>) -> bool {
        kind == "order" && id.is_none() && self.tab == "counter"
    }

    pub(super) fn set_tab(&mut self, query: &HashMap<String, String>) {
        self.tab = if query.get("tab").map(String::as_str) == Some("counter") {
            "counter"
        } else {
            "orders"
        };
    }

    pub(super) fn reset_payment_fields(&mut self) {
        self.cash_received.clear();
        self.first_method = "cash".into();
        self.split_method.clear();
        self.split_amount.clear();
        self.payment_ref.clear();
        self.payment_open = false;
    }

    fn reset_for_company_change(&mut self) {
        self.basket.clear();
        self.reset_payment_fields();
        self.customer = None;
        self.customer_kind.clear();
        self.customer_code.clear();
        self.customer_name.clear();
        self.customer_search.clear();
        self.customer_open = false;
        self.reference.clear();
        self.last_sale = None;
        self.recalculate();
    }

    fn pricing_customer(&self) -> Option<(String, i64)> {
        self.customer
            .as_deref()
            .and_then(|chosen| chosen.split_once(':'))
            .filter(|(kind, _)| matches!(*kind, "company" | "person"))
            .and_then(|(kind, id)| Some((kind.to_owned(), id.parse::<i64>().ok()?)))
            .filter(|(_, id)| *id > 0)
            .or_else(|| self.walk_in_customer.clone())
    }

    pub(super) fn apply_prices(&mut self, facts: &Value) -> Result<bool> {
        let amount = |value: &Value, key| {
            Decimal::from_str(prepare::text(value, key)).map_err(|_| Error::Internal)
        };
        let lines = facts["lines"]
            .as_array()
            .filter(|lines| lines.len() == self.basket.len())
            .ok_or(Error::Internal)?;
        let subtotal = amount(facts, "subtotal")?;
        let tax_total = amount(facts, "tax_total")?;
        let total = amount(facts, "total")?;
        let mut changed =
            total != self.total || subtotal != self.subtotal || tax_total != self.tax_total;
        for (item, line) in self.basket.iter_mut().zip(lines) {
            let price = amount(line, "unit_price")?;
            let rate = amount(line, "tax_rate")?;
            let line_total = amount(line, "total")?;
            let code = line["tax_code"].as_str();
            changed |= item.unit_price(self.places) != Some(price)
                || item.tax_code.as_deref() != code
                || item.tax_rate != rate
                || item.total != line_total;
            if !item.price_overridden {
                item.set_price(Some(price), self.places);
            }
            item.tax_code = code.map(str::to_owned);
            item.tax_rate = rate;
            item.total = line_total;
        }
        self.subtotal = subtotal;
        self.tax_total = tax_total;
        self.total = total;
        Ok(changed)
    }

    pub(super) fn recalculate(&mut self) {
        // money-rounding: self.places comes from the loaded Core Currency minor_units.
        let places = Places::new(self.places);
        let mut sub = Decimal::ZERO;
        let mut tax = Decimal::ZERO;
        for item in &mut self.basket {
            item.total = Decimal::ZERO;
            let (Some(quantity), Some(price)) = (item.quantity(), item.unit_price(self.places))
            else {
                continue;
            };
            if let Ok((n, t)) = line::amounts(
                places,
                quantity,
                price,
                item.tax_rate,
                self.prices_include_tax,
            ) {
                item.total = n + t;
                sub += n;
                tax += t;
            }
        }
        self.subtotal = bilibi_locale::round_money(sub, self.places);
        self.tax_total = bilibi_locale::round_money(tax, self.places);
        self.total = bilibi_locale::round_money(sub + tax, self.places);
    }
}

fn rate_for_code(
    codes: Option<&[bilibi_ports::TaxCode]>,
    code: Option<&str>,
) -> (Option<String>, Decimal) {
    let Some(clean) = tax::code_key(code) else {
        return (None, Decimal::ZERO);
    };
    let Some(list) = codes else {
        return (None, Decimal::ZERO);
    };
    if let Some(found) = list.iter().find(|tc| tc.code.eq_ignore_ascii_case(&clean)) {
        (Some(found.code.clone()), found.rate.normalize())
    } else {
        (None, Decimal::ZERO)
    }
}

impl DocState {
    pub(super) async fn load_counter(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        if !self.counter.is_active(self.kind, self.id) {
            return Ok(());
        }
        let company = self
            .list
            .filters
            .get("company")
            .and_then(|s| s.split(',').next())
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|id| *id > 0)
            .or_else(|| self.writing_company(scope))
            .or_else(|| self.companies.first().map(|c| c.id).filter(|id| *id > 0));
        let previous = self.counter.company_id;
        self.counter.company_id = company;
        if previous.is_some() && previous != company {
            self.counter.reset_for_company_change();
        }
        let Some(co) = company else {
            self.counter.shelf.clear();
            return Ok(());
        };

        {
            let client = db.get().await?;
            self.manage = crate::companies::holds(&**client, scope, co, crate::MANAGE)
                .await
                .is_ok();
            self.confirm = crate::companies::holds(&**client, scope, co, crate::CONFIRM)
                .await
                .is_ok();
            let org = OrganisationId::new(co).ok();
            let curr = match self.currencies.base(&**client, scope, org).await? {
                Some(c) => Some(c),
                None => self.currencies.base(&**client, scope, None).await?,
            };
            if let Some(curr) = curr {
                self.counter.currency_code = curr.code;
                self.counter.places = curr.minor_units;
            } else if let Some(first) = self.currency_choices.first() {
                self.counter.currency_code = first.value.clone();
                if let Some(c) = self
                    .currencies
                    .get(&**client, scope, &self.counter.currency_code)
                    .await?
                {
                    self.counter.places = c.minor_units;
                }
            }
            if self.counter.tax_loaded_company != Some(co) {
                self.counter.prices_include_tax =
                    counter_settings::prices_include_tax(&**client, scope, co)
                        .await
                        .unwrap_or(false);
                self.counter.tax_loaded_company = Some(co);
            }
            self.counter.company_default_tax =
                counter_settings::default_tax_code(&**client, scope, co)
                    .await
                    .unwrap_or(None);
            let walk_in = counter_settings::effective_walk_in(&**client, scope, co)
                .await
                .ok()
                .flatten();
            self.counter.walk_in_customer = walk_in.as_ref().map(|w| (w.kind.clone(), w.id));
            self.counter.walk_in_label = walk_in
                .map(|w| w.name)
                .unwrap_or_else(|| DEFAULT_WALK_IN_NAME.into());
        }

        self.tax_codes = self.sales.tax_codes(db, scope, co).await?;
        let rules_map: HashMap<i64, ProductRule> = {
            let client = db.get().await?;
            product_rules::list_product_rules(&**client, scope.tenant(), co)
                .await?
                .into_iter()
                .map(|r| (r.product_id, r))
                .collect()
        };

        let shelf = {
            let client = db.get().await?;
            let today = prepare::today(&**client, scope, co).await?;
            let pricing = self.counter.pricing_customer();
            let kind = pricing.as_ref().map(|(kind, _)| kind.as_str());
            let customer_id = pricing.as_ref().map(|(_, id)| *id);
            let (rows, _) = self
                .products
                .list(
                    &**client,
                    scope,
                    &ProductQuery {
                        search: &self.counter.search,
                        status: "active",
                        category: "",
                        sort: "name",
                        desc: false,
                        limit: 48,
                        offset: 0,
                    },
                )
                .await?;
            let mut items = Vec::with_capacity(rows.len());
            for prod in rows {
                let price = if self.counter.currency_code.is_empty() {
                    None
                } else {
                    catalog::resolve_unit_price(
                        &**client,
                        scope,
                        co,
                        kind,
                        customer_id,
                        prod.id,
                        &self.counter.currency_code,
                        Decimal::ONE,
                        &today,
                        &self.products,
                    )
                    .await
                    .map_err(|_| Error::Internal)?
                };
                let rule = rules_map.get(&prod.id);
                let raw_tax = rule
                    .and_then(|r| r.default_tax_code.as_deref())
                    .or(self.counter.company_default_tax.as_deref());
                let (tax_code, tax_rate) = rate_for_code(self.tax_codes.as_deref(), raw_tax);
                items.push(ShelfItem {
                    id: prod.id,
                    name: prod.name,
                    unit: prod.base_unit,
                    unit_price: price,
                    default_tax_code: tax_code,
                    tax_rate,
                });
            }
            items
        };
        self.counter.shelf = shelf;
        self.load_counter_customer_picker(db, scope).await?;
        self.counter.recalculate();
        if self.manage && self.confirm && !self.counter.basket.is_empty() {
            if let Ok(input) = self.counter.sale_input(co) {
                let client = db.get().await?;
                if let Ok(review) = counter_sale::preview_order(&**client, scope, co, &input).await
                {
                    self.counter.apply_prices(&review["facts"])?;
                }
            }
        }
        Ok(())
    }

    async fn load_counter_customer_picker(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        let mut selected = None;
        if let Some(chosen) = self.counter.customer.clone() {
            if let Some((kind, raw_id)) = chosen.split_once(':') {
                if matches!(kind, "company" | "person") {
                    let resolved = self
                        .records
                        .resolve(db, scope, &[Reference::new(kind, raw_id)])
                        .await?;
                    if let Some(found) = resolved.first() {
                        let pill = found.pill("counter-customer-chosen", self.framed);
                        selected = Some((chosen, pill));
                    }
                }
            }
        }
        let hits = if selected.is_none() && !self.counter.customer_search.is_empty() {
            self.records
                .search(
                    db,
                    scope,
                    &["company", "person"],
                    &self.counter.customer_search,
                )
                .await?
        } else {
            Vec::new()
        };
        let selected_ref = selected
            .as_ref()
            .map(|(val, pill)| (val.as_str(), pill.clone()));
        let picker = RecordPicker::new(
            "counter-customer",
            "form",
            "customer",
            "Customer",
            &self.counter.customer_search,
            &self.records.picker_hits(&hits),
            selected_ref,
            ("counter_pick_customer", "counter_clear_customer"),
            Vec::new(),
        );
        self.counter.customer_picker = render(&picker)?;
        Ok(())
    }
}
