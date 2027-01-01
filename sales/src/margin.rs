//! Read-only draft estimates. Cost stays out of document facts, events and print models.
use crate::{line, prepare, prepare::text, tax, Sales, MARGIN_VIEW};
use bilibi_currency::{Currencies, Currency, Date};
use bilibi_ports::{Ports, TaxCode};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use tokio_postgres::Client;

const INVENTORY: &str = "factory/inventory.sales_line_cost";

#[derive(Serialize)]
struct Request<'a> {
    company_id: i64,
    product_id: i64,
    unit: &'a str,
    quantity: String,
    price_on: String,
    currency_code: &'a str,
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct CostKey {
    company_id: i64,
    product_id: i64,
    unit: String,
    quantity: String,
    price_on: String,
    currency_code: String,
}

impl Request<'_> {
    fn key(&self) -> CostKey {
        CostKey {
            company_id: self.company_id,
            product_id: self.product_id,
            unit: self.unit.to_owned(),
            quantity: self.quantity.clone(),
            price_on: self.price_on.clone(),
            currency_code: self.currency_code.to_owned(),
        }
    }
}

/// Answers kept for the mounted draft page, keyed by everything the cost port
/// is asked. One live edit only asks the port again for a line whose request
/// changed; a fresh page mount starts with no answers.
#[derive(Default)]
pub(crate) struct CostCache {
    answers: HashMap<CostKey, Result<Answer, String>>,
    used: HashSet<CostKey>,
}

impl CostCache {
    fn finish_load(&mut self) {
        let used = std::mem::take(&mut self.used);
        self.answers.retain(|key, _| used.contains(key));
    }
}

#[derive(Clone, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Answer {
    Missing { missing: String },
    Cost(Cost),
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cost {
    unit_cost: String,
    currency_code: String,
    unit: String,
    effective_on: String,
    basis: String,
}

impl Cost {
    fn checked(&self, unit: &str, on: Date) -> Result<(Decimal, Date), String> {
        let effective_on = self
            .effective_on
            .parse::<Date>()
            .map_err(|_| "Unknown cost date.")?;
        if effective_on > on || unit != self.unit || self.basis.trim().is_empty() {
            return Err("No matching cost for this unit and date.".into());
        }
        let price = Decimal::from_str_exact(&self.unit_cost)
            .ok()
            .filter(|c| *c > Decimal::ZERO)
            .ok_or("Unknown unit cost.")?;
        Ok((price, effective_on))
    }
}

#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Amounts {
    pub net: Decimal,
    pub cost: Decimal,
}

impl Amounts {
    pub(crate) fn profit(self) -> Decimal {
        self.net - self.cost
    }

    pub(crate) fn percent(self) -> Option<Decimal> {
        self.profit()
            .checked_div(self.net)?
            .checked_mul(Decimal::ONE_HUNDRED)
    }

    fn add(self, other: Self) -> Option<Self> {
        Some(Self {
            net: self.net.checked_add(other.net)?,
            cost: self.cost.checked_add(other.cost)?,
        })
    }
}

pub(crate) struct Estimate {
    pub amounts: Amounts,
    pub basis: String,
    pub unit_cost: String,
    pub effective_on: Date,
    pub exchange: Option<(Decimal, Date)>,
}

pub(crate) type Line = Result<Estimate, String>;

pub(crate) fn total(lines: &[Line]) -> Option<Amounts> {
    lines.iter().try_fold(Amounts::default(), |sum, line| {
        sum.add(line.as_ref().ok()?.amounts)
    })
}

pub(crate) struct Draft<'a> {
    pub company: i64,
    pub currency: &'a Currency,
    pub on: Date,
    pub inclusive: bool,
    pub codes: Option<&'a [TaxCode]>,
}

// An extension may decline an unrelated product with null. A missing input or
// a failed lookup must never silently substitute a different costing method.
async fn lookup(
    ports: &Ports,
    client: &Client,
    scope: &Scope,
    cache: &mut CostCache,
    request: &Request<'_>,
) -> Result<Answer, String> {
    let key = request.key();
    cache.used.insert(key.clone());
    if let Some(answer) = cache.answers.get(&key) {
        return answer.clone();
    }
    let answer = lookup_uncached(ports, client, scope, request).await;
    cache.answers.insert(key, answer.clone());
    answer
}

async fn lookup_uncached(
    ports: &Ports,
    client: &Client,
    scope: &Scope,
    request: &Request<'_>,
) -> Result<Answer, String> {
    let mut overrides = ports
        .ids()
        .filter(|id| *id != INVENTORY && id.ends_with(".sales_line_cost"));
    let preferred = overrides.next();
    if overrides.next().is_some() {
        return Err("More than one cost source applies.".into());
    }
    for id in preferred.into_iter().chain([INVENTORY]) {
        if ports.available(id) {
            let answer: Option<Answer> = ports
                .call(client, scope, id, request)
                .await
                .map_err(|_| "Cost unavailable.")?;
            if let Some(answer) = answer {
                return Ok(answer);
            }
        }
    }
    Err("No cost for this product.".into())
}

impl Sales {
    pub(crate) async fn draft_costs(
        &self,
        client: &Client,
        scope: &Scope,
        currencies: &Currencies,
        cache: &mut CostCache,
        draft: &Draft<'_>,
        lines: &[Value],
    ) -> Option<Vec<Line>> {
        bilibi_company::authorize_work_target(client, scope, draft.company, MARGIN_VIEW)
            .await
            .ok()?;
        let mut result = Vec::with_capacity(lines.len());
        for row in lines {
            result.push(
                draft
                    .estimate(&self.ports, client, scope, currencies, cache, row)
                    .await,
            );
        }
        cache.finish_load();
        Some(result)
    }
}

impl Draft<'_> {
    fn net(&self, row: &Value, qty: Decimal) -> Result<Decimal, String> {
        let price =
            line::unit_price(row, self.currency.minor_units).map_err(|_| "Enter a unit price.")?;
        let rate = if self.inclusive {
            let rate = tax::parse_optional_rate(row).map_err(|_| "Check the tax rate.")?;
            match rate {
                Some(rate) => rate,
                None => {
                    let code = prepare::optional_text(row, "tax_code", 50)
                        .map_err(|_| "Check the tax code.")?;
                    tax::resolve_line(code, None, self.codes, false)
                        .map_err(|_| "Enter the included tax rate.")?
                        .1
                }
            }
        } else {
            Decimal::ZERO
        };
        line::amounts(self.currency.places(), qty, price, rate, self.inclusive)
            .map(|(net, _)| net)
            .map_err(|_| "Check the line amount.".into())
    }

    async fn estimate(
        &self,
        ports: &Ports,
        client: &Client,
        scope: &Scope,
        currencies: &Currencies,
        cache: &mut CostCache,
        row: &Value,
    ) -> Line {
        let product_id = row["product_id"]
            .as_i64()
            .filter(|id| *id > 0)
            .ok_or("No cost without a product.")?;
        let qty =
            prepare::decimal(row, "quantity", true).map_err(|_| "Enter a quantity above zero.")?;
        let unit = text(row, "unit").trim();
        if unit.is_empty() {
            return Err("Enter a unit to check cost.".into());
        }
        let net = self.net(row, qty)?;
        let request = Request {
            company_id: self.company,
            product_id,
            quantity: qty.normalize().to_string(),
            unit,
            price_on: self.on.to_string(),
            currency_code: &self.currency.code,
        };
        let source = match lookup(ports, client, scope, cache, &request).await? {
            Answer::Cost(source) => source,
            Answer::Missing { missing } => return Err(format!("Cost unavailable. {missing}")),
        };
        let (price, effective_on) = source.checked(unit, self.on)?;
        let currency_code = source.currency_code;
        let places = self.currency.places();
        let (cost, exchange) = if currency_code == self.currency.code {
            (places.line(qty, price), None)
        } else {
            let extended = price.checked_mul(qty).ok_or("Check the line cost.")?;
            let quote = currencies
                .rate(client, scope, &currency_code, &self.currency.code, self.on)
                .await
                .map_err(|_| "Exchange rate unavailable.")?
                .map_err(|_| {
                    format!(
                        "No exchange rate from {currency_code} to {} for the pricing date.",
                        self.currency.code
                    )
                })?;
            (
                places.convert(extended, &quote),
                Some((quote.rate, quote.rate_date)),
            )
        };
        let cost = cost.ok_or("Check the line cost.")?;
        Ok(Estimate {
            amounts: Amounts { net, cost },
            basis: source.basis,
            unit_cost: format!(
                "{currency_code} {} per {unit}",
                bilibi_locale::money_in_full(price, price.normalize().scale())
            ),
            effective_on,
            exchange,
        })
    }
}
