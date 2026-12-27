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

#[derive(Serialize)]
struct Request<'a> {
    company_id: i64,
    product_id: i64,
    unit: &'a str,
    quantity: String,
    price_on: String,
    currency_code: &'a str,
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

// An extension may decline an unrelated product with null. A missing input or
// a failed lookup must never silently substitute a different costing method.
async fn lookup(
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
                    .estimate(&self.ports, client, scope, currencies, row)
                    .await,
            );
        }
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
        let source = match lookup(ports, client, scope, &request).await? {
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
                bilibi_locale::money_in_full(price, 0)
            ),
            effective_on,
            exchange,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn estimate(net: i64, cost: i64) -> Line {
        Ok(Estimate {
            amounts: Amounts {
                net: net.into(),
                cost: cost.into(),
            },
            basis: "Weighted average".into(),
            unit_cost: cost.to_string(),
            effective_on: "2026-01-01".parse().unwrap(),
            exchange: None,
        })
    }

    #[test]
    fn net_sales_is_the_denominator_even_for_losses() {
        let amounts = total(&[estimate(100, 80)]).unwrap();
        assert_eq!(amounts.profit(), Decimal::from(20));
        assert_eq!(amounts.percent(), Some(Decimal::from(20)));
        let markup = amounts.profit() * Decimal::ONE_HUNDRED / amounts.cost;
        assert_eq!(markup, Decimal::from(25));
        let loss = total(&[estimate(50, 80)]).unwrap();
        assert_eq!(loss.profit(), Decimal::from(-30));
        assert_eq!(loss.percent(), Some(Decimal::from(-60)));
        let free = total(&[estimate(0, 80)]).unwrap();
        assert_eq!(free.profit(), Decimal::from(-80));
        assert_eq!(free.percent(), None);
    }

    #[test]
    fn sum_amounts_before_dividing_and_never_treat_unknown_as_zero() {
        let amounts = total(&[estimate(100, 80), estimate(300, 200)]).unwrap();
        assert_eq!(amounts.profit(), Decimal::from(120));
        assert_eq!(amounts.percent(), Some(Decimal::from(30)));
        assert_eq!(total(&[estimate(100, 80), Err("Unknown".into())]), None);
    }

    #[test]
    fn a_cost_is_for_one_unit_and_cannot_come_from_the_future() {
        let on = "2026-02-01".parse().unwrap();
        let answer: Answer = serde_json::from_value(json!({
            "unit_cost":"0.0125","unit":"kg","currency_code":"MYR",
            "effective_on":"2026-01-30","basis":"Weighted average"
        }))
        .unwrap();
        let Answer::Cost(mut cost) = answer else {
            panic!("expected a cost")
        };
        assert_eq!(cost.checked("kg", on).unwrap().0, Decimal::new(125, 4));
        assert!(cost.checked("roll", on).is_err());
        assert!(cost.checked("kg", "2026-01-29".parse().unwrap()).is_err());
        for missing in ["0", "-1", "", "unknown"] {
            cost.unit_cost = missing.into();
            assert!(cost.checked("kg", on).is_err());
        }
        assert!(
            serde_json::from_value::<Answer>(json!({"missing":"No weight","unit_cost":"1"}))
                .is_err()
        );
    }

    #[test]
    fn tax_included_uses_the_same_net_as_the_order() {
        let currency = Currency {
            code: "MYR".into(),
            numeric_code: "458".into(),
            name: "Ringgit".into(),
            common_names: vec![],
            minor_units: 2,
            withdrawn: false,
            used: true,
        };
        let mut draft = Draft {
            company: 1,
            currency: &currency,
            on: "2026-03-05".parse().unwrap(),
            inclusive: true,
            codes: None,
        };
        let row = json!({"unit_price":"54.00","tax_rate":"8"});
        assert_eq!(
            draft.net(&row, Decimal::from(2)).unwrap(),
            Decimal::from(100)
        );
        assert!(draft
            .net(&json!({"unit_price":"54"}), Decimal::from(2))
            .is_err());
        draft.inclusive = false;
        assert_eq!(
            draft.net(&row, Decimal::from(2)).unwrap(),
            Decimal::from(108)
        );
        assert_eq!(
            draft
                .net(&json!({"unit_price":"0.0125"}), Decimal::from(10))
                .unwrap(),
            Decimal::new(13, 2)
        );
    }
}
