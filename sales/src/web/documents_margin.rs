//! Only the staff entry page receives these fragments. Rebuild them for every
//! live response, including a change of company, a copy or a refused grid edit.
use super::{documents::DocState, render};
use crate::{
    margin::{self, Amounts, Draft},
    prepare::{self, text},
};
use askama::Template;
use bilibi_currency::Currency;
use bilibi_database::{Db, Result};
use bilibi_locale::money;
use bilibi_tenancy::Scope;
use bilibi_ui::Html;
use rust_decimal::Decimal;

#[derive(Default)]
pub(super) struct Margins {
    pub counter_total: Option<String>,
    pub inline: Vec<Html>,
    pub summary: Vec<Html>,
}

#[derive(Template)]
#[template(
    source = r#"<div data-print-hide role="status" class="mt-2 space-y-1 text-sm tabular-nums">
<strong class="{% if loss %}text-danger-ink{% else %}text-ink{% endif %}">{{ label }} · {{ value }}</strong>
{% if !detail.is_empty() %}<p class="text-xs text-ink-muted">{{ detail }}</p>{% endif %}
</div>"#,
    ext = "html"
)]
struct Margin {
    label: String,
    value: String,
    loss: bool,
    detail: String,
}

impl Margin {
    fn known(label: String, amounts: Amounts, currency: &Currency, detail: String) -> Self {
        let loss = amounts.profit() < Decimal::ZERO;
        let percent = amounts
            .percent()
            // money-rounding: percentages show two decimals in every currency.
            .map(|p| format!("{}% of net sales", money(p, 2)))
            .unwrap_or_else(|| "No percentage at zero sales".into());
        Self {
            label,
            value: format!(
                "{}{} {} · {percent}",
                if loss { "Loss " } else { "" },
                currency.code,
                money(amounts.profit(), currency.minor_units)
            ),
            loss,
            detail,
        }
    }

    fn unknown(label: String, value: &str) -> Self {
        Self {
            label,
            value: value.into(),
            loss: false,
            detail: String::new(),
        }
    }
}

// Cashiers need the selling total even when they cannot see costs.
fn counter_total(draft: &Draft<'_>, rows: &[serde_json::Value]) -> Option<String> {
    let currency = draft.currency;
    let total = rows.iter().try_fold(Decimal::ZERO, |sum, row| {
        let qty = prepare::decimal(row, "quantity", true).ok()?;
        let price = crate::line::unit_price(row, currency.minor_units).ok()?;
        let code = prepare::optional_text(row, "tax_code", 50).ok()?;
        let mut rate = crate::tax::parse_optional_rate(row).ok()?;
        if draft.codes.is_none() && code.is_none() && rate.is_none() {
            rate = Some(Decimal::ZERO);
        }
        let (_, rate) = crate::tax::resolve_line(code, rate, draft.codes, false).ok()?;
        let (net, tax) =
            crate::line::amounts(currency.places(), qty, price, rate, draft.inclusive).ok()?;
        sum.checked_add(net)?.checked_add(tax)
    })?;
    Some(format!(
        "{} {}",
        money(total, currency.minor_units),
        currency.code
    ))
}

impl DocState {
    pub(super) async fn draft_margins(&mut self, db: &Db, scope: &Scope) -> Result<Margins> {
        let mut view = Margins::default();
        if !matches!(self.kind, "quotation" | "order") || self.previewing {
            return Ok(view);
        }
        let Some(company) = self.writing_company(scope) else {
            return Ok(view);
        };
        let client = db.get().await?;
        let sql = &**client;
        let input;
        let inline = self.editing && !self.copies_quotation();
        let (facts, rows) = if self.editing {
            input = if inline {
                self.input(scope)
            } else {
                let Ok(Some((_, quote))) = crate::from_quotation::load_source_quotation(
                    sql,
                    scope,
                    company,
                    self.kind,
                    &self.input(scope),
                )
                .await
                else {
                    return Ok(view);
                };
                quote.facts
            };
            let rows = input["lines"].as_array().cloned();
            (&input, rows)
        } else if let Some(record) = self
            .record
            .as_ref()
            .filter(|r| r.status == "draft" && !crate::external::is_marked(r))
        {
            let rows = self
                .grid_lines(record)
                .cloned()
                .or_else(|| record.facts["lines"].as_array().cloned());
            (&record.facts, rows)
        } else {
            return Ok(view);
        };
        let Some(rows) = rows.filter(|r| !r.is_empty()) else {
            return Ok(view);
        };
        let date = match text(facts, "price_on") {
            "" => prepare::today(sql, scope, company).await?,
            date => date.to_owned(),
        };
        let code = text(facts, "currency_code");
        let currency = if self.can_post_counter_sale && code.is_empty() {
            let org = bilibi_party_ids::OrganisationId::new(company).ok();
            self.currencies.base(sql, scope, org).await?
        } else {
            self.currencies.get(sql, scope, code).await?
        };
        let (Some(currency), Ok(on)) = (currency, date.parse()) else {
            if bilibi_company::authorize_work_target(sql, scope, company, crate::MARGIN_VIEW)
                .await
                .is_ok()
            {
                view.summary.push(render(&Margin::unknown(
                    "Document margin incomplete".into(),
                    "Choose a currency and pricing date.",
                ))?);
            }
            return Ok(view);
        };
        let draft = Draft {
            company,
            currency: &currency,
            on,
            inclusive: facts["prices_include_tax"].as_bool().unwrap_or(false),
            codes: self.tax_codes.as_deref(),
        };
        if self.can_post_counter_sale && inline {
            view.counter_total = counter_total(&draft, &rows);
        }
        // Typed lines have no catalogue cost to show.
        if rows.iter().all(|row| row["product_id"].is_null()) {
            return Ok(view);
        }
        let Some(estimates) = self
            .sales
            .draft_costs(
                sql,
                scope,
                &self.currencies,
                &mut self.draft_costs,
                &draft,
                &rows,
            )
            .await
        else {
            return Ok(view);
        };
        // The create operation omits empty slots. Keep the margin next to its
        // original price even when a preceding line was cleared.
        let mut slots = (0..self.line_count).filter(|i| self.has_create_line(*i));
        if inline {
            view.inline.resize(self.line_count, Html::EMPTY);
        }
        for (index, estimate) in estimates.iter().enumerate() {
            let label = if inline {
                "Line margin".into()
            } else {
                format!("Line {} margin", index + 1)
            };
            let row = match estimate {
                Ok(item) => {
                    let mut detail = format!(
                        "Cost {} · {} · {}",
                        item.unit_cost,
                        item.basis,
                        self.display.render_date(item.effective_on)
                    );
                    if let Some((rate, date)) = item.exchange {
                        detail.push_str(&format!(
                            " · × {} to {} · {}",
                            rate.normalize(),
                            currency.code,
                            self.display.render_date(date)
                        ));
                    }
                    Margin::known(label, item.amounts, &currency, detail)
                }
                Err(reason) => Margin::unknown(label, reason),
            };
            if inline {
                if let Some(slot) = slots.next() {
                    view.inline[slot] = render(&row)?;
                }
            } else {
                view.summary.push(render(&row)?);
            }
        }
        let total = match margin::total(&estimates) {
            Some(sum) => Margin::known("Document margin".into(), sum, &currency, String::new()),
            None => Margin::unknown(
                "Document margin".into(),
                "Cost missing on one or more lines.",
            ),
        };
        view.summary.push(render(&total)?);
        Ok(view)
    }
}
