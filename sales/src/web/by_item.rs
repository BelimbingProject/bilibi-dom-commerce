//! A comparison table on the existing Sales orders page.
use super::{
    counter_view, current_company, documents::DocState, format_money, format_quantity, render,
};
use crate::by_item::{self, Report};
use askama::Template;
use bilibi_database::{Error, Result};
use bilibi_tenancy::{ReadClient, Scope};
use bilibi_ui::*;
use jiff::{civil::Date, ToSpan};
use rust_decimal::Decimal;

impl DocState {
    pub(super) fn by_item(&self) -> bool {
        self.kind == "order"
            && self.id.is_none()
            && self
                .column_params
                .get("tab")
                .is_some_and(|tab| tab == "items")
    }
}

#[derive(Template)]
#[template(path = "by_item.html")]
struct ByItem {
    tabs: Html,
    controls: Html,
    body: Html,
    pages: Html,
}

pub(super) async fn view(state: &DocState, client: &dyn ReadClient, scope: &Scope) -> Result<Html> {
    let mut view = ByItem {
        tabs: counter_view::render_order_tabs(state)?,
        controls: Html::EMPTY,
        body: Html::EMPTY,
        pages: Html::EMPTY,
    };
    let q = &state.column_params;
    let company = match q.get("company").filter(|v| !v.is_empty()) {
        Some(raw) => raw.parse().ok(),
        None => current_company(scope).or_else(|| match state.companies.as_slice() {
            [only] => Some(only.id),
            _ => None,
        }),
    };
    let Some(company) = state.companies.iter().find(|c| Some(c.id) == company) else {
        view.body = Html::text("Choose a company in Orders to see its sales.");
        return render(&view);
    };
    let monthly = q.get("period").is_some_and(|p| p == "month");
    let quantity = q.get("measure").is_some_and(|p| p == "quantity");
    let page = params::positive_id(q.get("items_page").map(String::as_str))
        .unwrap_or(1)
        .min(1_000_000);
    let today = crate::prepare::today(client, scope, company.id)
        .await?
        .parse::<Date>()
        .map_err(|_| Error::Internal)?;
    let end = q
        .get("end")
        .and_then(|v| by_item::parse_date(v))
        .unwrap_or(today);
    let report = by_item::read(client, scope, company.id, Some(end), monthly, page).await?;
    let address = |date: Date, months: bool, qty: bool, number: i64| {
        let mut query = q.clone();
        query.insert("company".into(), company.id.to_string());
        query.insert("end".into(), date.to_string());
        query.insert("period".into(), if months { "month" } else { "day" }.into());
        query.insert(
            "measure".into(),
            if qty { "quantity" } else { "sales" }.into(),
        );
        query.insert("items_page".into(), number.to_string());
        params::address("/commerce/sales-orders", &query)
    };
    let button = |label: &str, date: Date, number: i64| {
        render(&Button {
            href: &address(date, monthly, quantity, number),
            body: Html::text(label),
            ..Button::default()
        })
    };
    let mut controls = vec![
        render(&Tabs {
            id: "item-measure",
            label: "Measure",
            class: "basis-32 min-w-40",
            tabs: vec![
                Tab::patch(&address(end, monthly, false, page), "Net sales", !quantity),
                Tab::patch(&address(end, monthly, true, page), "Quantity", quantity),
            ],
        })?,
        render(&Tabs {
            id: "item-period",
            label: "Period",
            class: "basis-32 shrink-0",
            tabs: vec![
                Tab::patch(&address(end, false, quantity, 1), "Daily", !monthly),
                Tab::patch(&address(end, true, quantity, 1), "Monthly", monthly),
            ],
        })?,
    ];
    let span = if monthly { 1.year() } else { 7.days() };
    if let Ok(prev) = end.checked_sub(span) {
        controls.push(button(
            if monthly {
                "Previous year"
            } else {
                "Previous week"
            },
            prev,
            1,
        )?);
    }
    let current = |date: Date| {
        if monthly {
            date.year() == today.year()
        } else {
            date == today
        }
    };
    if !current(end) {
        controls.push(button(
            if monthly { "This year" } else { "Last 7 days" },
            today,
            1,
        )?);
    }
    if let Ok(next) = end.checked_add(span) {
        if next < today && !current(next) {
            controls.push(button(
                if monthly { "Next year" } else { "Next week" },
                next,
                1,
            )?);
        }
    }
    let period = if monthly {
        end.year().to_string()
    } else {
        format!(
            "{} – {}",
            state
                .display
                .render_date(end.checked_sub(6.days()).map_err(|_| Error::Invalid)?),
            state.display.render_date(end)
        )
    };
    view.controls = render(&SectionHeading {
        title: &format!("{} · {period}", company.name),
        description: "Confirmed orders less received returns, before tax.",

        ..SectionHeading::default()
    })?;
    view.controls.push(&render(&Cluster { parts: controls })?);
    view.body = table(state, &report, quantity)?;
    let mut pages = Vec::new();
    if page > 1 {
        pages.push(button("Previous items", end, page - 1)?);
    }
    if report.has_more {
        pages.push(button("More items", end, page + 1)?);
    }
    if !pages.is_empty() {
        view.pages = render(&Cluster { parts: pages })?;
    }
    render(&view)
}

// Match the two-line name and code used in Finance comparison tables.
#[derive(Template)]
#[template(
    source = r#"<span class="line-clamp-2" title="{{ name }}">{{ name }}</span><span class="block text-xs font-normal tabular-nums text-ink-muted">{{ detail }}</span>"#,
    ext = "html"
)]
struct ItemLabel<'a> {
    name: &'a str,
    detail: String,
}

fn table(state: &DocState, report: &Report, quantity: bool) -> Result<Html> {
    let numeric = |key: &str, label: &str| {
        FlexColumn::new(key, key, label)
            .fixed()
            .unsortable()
            .typed(ColumnType::Decimal)
            .right()
    };
    let mut columns = vec![
        FlexColumn::new("item", "item", "Item").fixed().unsortable(),
        numeric("total", "Total"),
    ];
    for (i, day) in report.dates.iter().enumerate().rev() {
        let date = day.parse::<Date>().map_err(|_| Error::Internal)?;
        let label = if report.monthly {
            state.display.month_label(date)
        } else {
            state.display.render_date(date)
        };
        columns.push(numeric(&format!("p{i}"), &label));
    }
    let mut rows = Vec::new();
    for (index, item) in report.items.iter().enumerate() {
        let label = render(&ItemLabel {
            name: &item.description,
            detail: [
                item.product_code.as_deref().unwrap_or_default(),
                &item.unit,
                &item.currency_code,
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(" · "),
        })?;
        let (key, total, format, empty) = if quantity {
            (
                "quantity",
                &item.quantity,
                format_quantity as fn(&str) -> String,
                format_quantity("0"),
            )
        } else {
            (
                "sales",
                &item.sales,
                format_money as fn(&str) -> String,
                empty_sales(&item.sales),
            )
        };
        let mut row = FlexRow::new(index.to_string())
            .slot("item", label)
            .cell("total", Cell::text(format(total)));
        for (i, date) in report.dates.iter().enumerate() {
            let value = item.periods[date][key]
                .as_str()
                .map_or_else(|| empty.clone(), format);
            row = row.cell(&format!("p{i}"), Cell::text(value));
        }
        rows.push(row);
    }
    let mut table = FlexTable::new("item-sales", columns, rows).phone_table();
    table.caption = "Sales by item";
    table.empty = Some(TableEmpty::Content(Html::text(if report.page > 1 {
        "No more items."
    } else {
        "No sales or returns in this period."
    })));
    render(&table)
}

fn empty_sales(total: &str) -> String {
    let places = total
        .trim()
        .parse::<Decimal>()
        .map_or(0, |amount| amount.scale());
    bilibi_locale::money_in_full(Decimal::ZERO, places)
}

#[cfg(test)]
mod tests {
    use super::empty_sales;

    #[test]
    fn empty_sales_keeps_currency_decimals() {
        assert_eq!(empty_sales("22.69"), "0.00");
        assert_eq!(empty_sales("0.00"), "0.00");
        assert_eq!(empty_sales("-12.50"), "0.00");
        assert_eq!(empty_sales("12.500"), "0.000");
        assert_eq!(empty_sales("1500"), "0");
    }
}
