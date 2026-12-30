//! Live state and shelf/basket loading for the Sales orders Counter tab
//! (`/commerce/sales-orders?tab=counter`).
use super::{documents::DocState, render};
use crate::{
    catalog,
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
use std::{collections::HashMap, str::FromStr};

pub(super) struct ShelfItem {
    pub id: i64,
    pub name: String,
    pub unit: String,
    pub unit_price: Option<Decimal>,
    pub default_tax_code: Option<String>,
}

#[derive(Clone)]
pub(super) struct BasketItem {
    // A fresh key for each addition, even when a removed product is tapped again.
    pub key: String,
    pub product_id: i64,
    pub name: String,
    pub unit: String,
    pub quantity: Decimal,
    pub quantity_input: String,
    pub unit_price: Option<Decimal>,
    pub price_overridden: bool,
    pub price_input: String,
    pub tax_code: Option<String>,
    pub tax_rate: Decimal,
    pub net: Decimal,
    pub tax: Decimal,
    pub total: Decimal,
}

impl BasketItem {
    pub(super) fn parsed_quantity(&self) -> Option<Decimal> {
        prepare::decimal(
            &serde_json::json!({"quantity": self.quantity_input}),
            "quantity",
            true,
        )
        .ok()
    }

    pub(super) fn parsed_price(&self) -> Option<Decimal> {
        let typed = bilibi_locale::ungrouped(&self.price_input)?;
        prepare::decimal(
            &serde_json::json!({ "unit_price": typed }),
            "unit_price",
            false,
        )
        .ok()
    }

    pub(super) fn set_price(&mut self, price: Option<Decimal>, places: u32) {
        self.unit_price = price;
        self.price_input = price
            .map(|p| bilibi_locale::unit_price(p, places).replace(',', ""))
            .unwrap_or_default();
    }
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
    pub matches: i64,
    pub today: Html,
    pub confirming_undo: Option<i64>,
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
            matches: 0,
            today: Html::EMPTY,
            confirming_undo: None,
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
        self.confirming_undo = None;
        self.tab = if query.get("tab").map(String::as_str) == Some("counter") {
            "counter"
        } else {
            "orders"
        };
    }

    fn reset_payment_fields(&mut self) {
        self.cash_received.clear();
        self.first_method = "cash".into();
        self.split_method.clear();
        self.split_amount.clear();
        self.payment_ref.clear();
        self.payment_open = false;
    }

    pub(super) fn reset_sale(&mut self) {
        // Reload the company's current default before showing the next sale.
        self.tax_loaded_company = None;
        self.basket.clear();
        self.reset_payment_fields();
        self.customer = None;
        self.customer_kind.clear();
        self.customer_code.clear();
        self.customer_name.clear();
        self.customer_search.clear();
        self.customer_open = false;
        self.reference.clear();
        self.customer_picker = Html::EMPTY;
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

    // A queued payment belongs to the basket the cashier saw. Tender edits
    // (including quick cash) alone must not invalidate that basket.
    pub(super) fn payment_version(&self) -> String {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut version = DefaultHasher::new();
        self.company_id.hash(&mut version);
        self.customer.hash(&mut version);
        self.customer_kind.hash(&mut version);
        self.customer_code.hash(&mut version);
        self.walk_in_customer.hash(&mut version);
        self.currency_code.hash(&mut version);
        self.prices_include_tax.hash(&mut version);
        for item in &self.basket {
            item.key.hash(&mut version);
            item.quantity_input.hash(&mut version);
            item.unit_price.hash(&mut version);
            item.tax_code.hash(&mut version);
            item.tax_rate.hash(&mut version);
        }
        self.total.hash(&mut version);
        format!("{:016x}", version.finish())
    }

    pub(super) fn recalculate(&mut self) {
        // money-rounding: self.places comes from the loaded Core Currency minor_units.
        let places = Places::new(self.places);
        let mut sub = Decimal::ZERO;
        let mut tax = Decimal::ZERO;
        for item in &mut self.basket {
            let Some(price) = item.unit_price else {
                item.net = Decimal::ZERO;
                item.tax = Decimal::ZERO;
                item.total = Decimal::ZERO;
                continue;
            };
            if let Ok((n, t)) = line::amounts(
                places,
                item.quantity,
                price,
                item.tax_rate,
                self.prices_include_tax,
            ) {
                item.net = n;
                item.tax = t;
                item.total = n + t;
                sub += n;
                tax += t;
            }
        }
        self.subtotal = bilibi_locale::round_money(sub, self.places);
        self.tax_total = bilibi_locale::round_money(tax, self.places);
        self.total = bilibi_locale::round_money(sub + tax, self.places);
    }

    pub(super) fn duplicate_cash(&self) -> bool {
        self.first_method.trim().eq_ignore_ascii_case("cash")
            && self.split_method.trim().eq_ignore_ascii_case("cash")
    }

    pub(super) fn change_preview(&self) -> String {
        let raw = self.cash_received.trim();
        if raw.is_empty() || self.total <= Decimal::ZERO || self.duplicate_cash() {
            return String::new();
        }
        let Ok(handed) = Decimal::from_str(raw) else {
            return String::new();
        };
        let second = Decimal::from_str(self.split_amount.trim())
            .ok()
            .filter(|_| !self.split_method.is_empty());
        let cash_needed = match second {
            Some(amount) if self.first_method == "cash" => (self.total - amount).max(Decimal::ZERO),
            Some(amount) if self.split_method == "cash" => amount,
            Some(_) => return String::new(),
            None => self.total,
        };
        if handed < cash_needed {
            return String::new();
        }
        let change = bilibi_locale::round_money(handed - cash_needed, self.places);
        format!(
            "{} {}",
            bilibi_locale::money(change, self.places),
            self.currency_code
        )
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
        let company = company.filter(|id| self.companies.iter().any(|c| c.id == *id));
        let previous = self.counter.company_id;
        self.counter.company_id = company;
        if previous.is_some() && previous != company {
            self.counter.reset_sale();
            self.counter.last_sale = None;
        }
        let Some(co) = company else {
            self.counter.shelf.clear();
            self.counter.today = Html::EMPTY;
            return Ok(());
        };

        {
            let client = db.get().await?;
            self.load_rights(&**client, scope, Some(co)).await?;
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
                        .map_err(|_| Error::Internal)?;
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
            let (rows, matches) = self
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
            self.counter.matches = matches;
            self.counter.today = self.counter_takings(&**client, scope, co).await?;
            let default_tax = |id| {
                let product = rules_map
                    .get(&id)
                    .and_then(|rule| rule.default_tax_code.as_deref());
                tax::default_tax(
                    self.tax_codes.as_deref().unwrap_or_default(),
                    product,
                    self.counter.company_default_tax.as_deref(),
                )
                .map(|tc| (Some(tc.code.clone()), tc.rate.normalize()))
                .unwrap_or_default()
            };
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
                let (tax_code, _) = default_tax(prod.id);
                items.push(ShelfItem {
                    id: prod.id,
                    name: prod.name,
                    unit: prod.base_unit,
                    unit_price: price,
                    default_tax_code: tax_code,
                });
            }
            if !self.counter.currency_code.is_empty() {
                for item in &mut self.counter.basket {
                    (item.tax_code, item.tax_rate) = default_tax(item.product_id);
                    if item.price_overridden {
                        continue;
                    }
                    let price = catalog::resolve_unit_price(
                        &**client,
                        scope,
                        co,
                        kind,
                        customer_id,
                        item.product_id,
                        &self.counter.currency_code,
                        item.quantity,
                        &today,
                        &self.products,
                    )
                    .await
                    .map_err(|_| Error::Internal)?;
                    item.set_price(price, self.counter.places);
                }
            }
            items
        };
        self.counter.shelf = shelf;
        self.load_counter_customer_picker(db, scope).await?;
        self.counter.recalculate();
        Ok(())
    }

    async fn counter_takings(
        &self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: i64,
    ) -> Result<Html> {
        use bilibi_ui::{StatItem, StatStrip};

        bilibi_company::authorize_work_target(client, scope, company, crate::VIEW).await?;
        let rows = client
            .query(
                include_str!("counter_today.sql"),
                &[&scope.tenant(), &company],
            )
            .await?;
        let mut strips = Html::EMPTY;
        let mut add = |currency: &str, places: u32, count: i64, amounts: [Decimal; 4]| {
            let noun = if count == 1 { "sale" } else { "sales" };
            strips.push(&render(&StatStrip {
                id: &format!("counter-today-{currency}"),
                title: &format!("Today · {count} paid {noun} · {currency}"),
                href: "",
                items: ["Cash", "Card", "QR", "Total"]
                    .into_iter()
                    .zip(amounts)
                    .map(|(label, amount)| {
                        StatItem::number(label, bilibi_locale::money(amount, places))
                    })
                    .collect(),
            })?);
            Ok::<_, Error>(())
        };
        if rows.is_empty() {
            add(
                &self.counter.currency_code,
                self.counter.places,
                0,
                [Decimal::ZERO; 4],
            )?;
        }
        for row in rows {
            let currency: &str = row.get(0);
            let places = if currency == self.counter.currency_code {
                self.counter.places
            } else {
                self.currencies
                    .get(client, scope, currency)
                    .await?
                    .ok_or(Error::Invalid)?
                    .minor_units
            };
            let amount = |i: usize| Decimal::from_str(row.get(i)).map_err(|_| Error::Invalid);
            add(
                currency,
                places,
                row.get(1),
                [amount(2)?, amount(3)?, amount(4)?, amount(5)?],
            )?;
        }
        Ok(strips)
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
