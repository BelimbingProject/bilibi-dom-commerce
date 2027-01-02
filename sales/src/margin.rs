//! Read-only draft estimates. Cost stays out of document facts, events and print models.
use crate::{line, prepare, prepare::text, tax, Sales, MARGIN_VIEW};
use bilibi_currency::{Currencies, Currency, Date};
use bilibi_ports::{Ports, TaxCode};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio_postgres::Client;

const INVENTORY: &str = "factory/inventory.sales_line_cost";
const INVENTORY_COSTS: &str = "factory/inventory.sales_line_costs";

#[derive(Serialize)]
struct LineRequest<'a> {
    product_id: i64,
    unit: &'a str,
    quantity: String,
    price_on: String,
    currency_code: &'a str,
}

#[derive(Serialize)]
struct Request<'a> {
    company_id: i64,
    #[serde(flatten)]
    line: LineRequest<'a>,
}

#[derive(Serialize)]
struct BatchRequest<'a> {
    company_id: i64,
    lines: Vec<LineRequest<'a>>,
}

#[derive(Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Answer {
    Missing { missing: String },
    Cost(Cost),
}

#[derive(Deserialize)]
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

struct Prepared {
    product_id: i64,
    qty: Decimal,
    unit: String,
    net: Decimal,
}

// An extension may decline an unrelated product with null. A missing input or
// a failed lookup must never silently substitute a different costing method.
async fn lookup_single_inventory(
    ports: &Ports,
    client: &Client,
    scope: &Scope,
    request: &Request<'_>,
) -> Result<Answer, String> {
    if !ports.available(INVENTORY) {
        return Err("No cost for this product.".into());
    }
    let answer: Option<Answer> = ports
        .call(client, scope, INVENTORY, request)
        .await
        .map_err(|_| "Cost unavailable.")?;
    answer.ok_or_else(|| "No cost for this product.".into())
}

async fn lookup_inventory_costs(
    ports: &Ports,
    client: &Client,
    scope: &Scope,
    request: &BatchRequest<'_>,
) -> Result<Vec<Answer>, String> {
    let answers: Vec<Answer> = ports
        .call(client, scope, INVENTORY_COSTS, request)
        .await
        .map_err(|_| "Cost unavailable.")?;
    if answers.len() != request.lines.len() {
        return Err("Cost unavailable.".into());
    }
    Ok(answers)
}

impl Sales {
    pub(crate) async fn draft_costs(
        &self,
        client: &Client,
        scope: &Scope,
        currencies: &Currencies,
        draft: &Draft<'_>,
        lines: &[Value],
    ) -> Option<Vec<Line>> {
        bilibi_company::authorize_work_target(client, scope, draft.company, MARGIN_VIEW)
            .await
            .ok()?;
        let mut overrides = self
            .ports
            .ids()
            .filter(|id| *id != INVENTORY && id.ends_with(".sales_line_cost"));
        let preferred = overrides.next();
        let ambiguous = overrides.next().is_some();
        let mut result: Vec<Option<Line>> = (0..lines.len()).map(|_| None).collect();
        let mut prepared = Vec::new();
        for (index, row) in lines.iter().enumerate() {
            match draft.prepare(row) {
                Ok(_) if ambiguous => {
                    result[index] = Some(Err("More than one cost source applies.".into()));
                }
                Ok(line) => prepared.push((index, line)),
                Err(reason) => result[index] = Some(Err(reason)),
            }
        }
        if ambiguous {
            return Some(
                result
                    .into_iter()
                    .map(|line| line.expect("resolved"))
                    .collect(),
            );
        }
        let mut needs_inventory = Vec::new();
        if let Some(override_id) = preferred {
            for (index, line) in prepared {
                let request = draft.request(&line);
                let answer: Option<Answer> =
                    match self.ports.call(client, scope, override_id, &request).await {
                        Ok(answer) => answer,
                        Err(_) => {
                            result[index] = Some(Err("Cost unavailable.".into()));
                            continue;
                        }
                    };
                match answer {
                    Some(answer) => {
                        result[index] = Some(
                            draft
                                .estimate_from(currencies, client, scope, &line, answer)
                                .await,
                        );
                    }
                    None => needs_inventory.push((index, line)),
                }
            }
        } else {
            needs_inventory = prepared;
        }
        if !needs_inventory.is_empty() {
            if self.ports.available(INVENTORY_COSTS) {
                let request = BatchRequest {
                    company_id: draft.company,
                    lines: needs_inventory
                        .iter()
                        .map(|(_, line)| draft.line_request(line))
                        .collect(),
                };
                match lookup_inventory_costs(&self.ports, client, scope, &request).await {
                    Ok(answers) => {
                        for ((index, line), answer) in needs_inventory.into_iter().zip(answers) {
                            result[index] = Some(
                                draft
                                    .estimate_from(currencies, client, scope, &line, answer)
                                    .await,
                            );
                        }
                    }
                    Err(reason) => {
                        for (index, _) in needs_inventory {
                            result[index] = Some(Err(reason.clone()));
                        }
                    }
                }
            } else {
                for (index, line) in needs_inventory {
                    let request = draft.request(&line);
                    let answer =
                        lookup_single_inventory(&self.ports, client, scope, &request).await;
                    result[index] = Some(match answer {
                        Ok(answer) => {
                            draft
                                .estimate_from(currencies, client, scope, &line, answer)
                                .await
                        }
                        Err(reason) => Err(reason),
                    });
                }
            }
        }
        Some(
            result
                .into_iter()
                .map(|line| line.expect("resolved"))
                .collect(),
        )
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

    fn prepare(&self, row: &Value) -> Result<Prepared, String> {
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
        Ok(Prepared {
            product_id,
            qty,
            unit: unit.to_owned(),
            net,
        })
    }

    fn request<'a>(&'a self, line: &'a Prepared) -> Request<'a> {
        Request {
            company_id: self.company,
            line: self.line_request(line),
        }
    }

    fn line_request<'a>(&'a self, line: &'a Prepared) -> LineRequest<'a> {
        LineRequest {
            product_id: line.product_id,
            unit: &line.unit,
            quantity: line.qty.normalize().to_string(),
            price_on: self.on.to_string(),
            currency_code: &self.currency.code,
        }
    }

    async fn estimate_from(
        &self,
        currencies: &Currencies,
        client: &Client,
        scope: &Scope,
        line: &Prepared,
        answer: Answer,
    ) -> Line {
        let source = match answer {
            Answer::Cost(source) => source,
            Answer::Missing { missing } => return Err(format!("Cost unavailable. {missing}")),
        };
        let unit = line.unit.as_str();
        let (price, effective_on) = source.checked(unit, self.on)?;
        let currency_code = source.currency_code;
        let places = self.currency.places();
        let (cost, exchange) = if currency_code == self.currency.code {
            (places.line(line.qty, price), None)
        } else {
            let extended = price.checked_mul(line.qty).ok_or("Check the line cost.")?;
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
            amounts: Amounts {
                net: line.net,
                cost,
            },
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
