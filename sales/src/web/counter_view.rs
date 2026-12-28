//! Askama view models for the Sales orders Counter tab and counter order details.
use super::{documents::DocState, format_money, render};
use crate::{prepare::text, Record, MODULE};
use askama::Template;
use bilibi_database::Result;
use bilibi_ui::*;
use rust_decimal::Decimal;
use std::str::FromStr;

struct LastSaleView {
    order_number: String,
    order_url: String,
    receipt_url: String,
    total_label: String,
    payment_label: String,
    change_label: String,
    undone: bool,
    return_number: String,
    return_url: String,
}

struct ProductCardView {
    id: i64,
    name: String,
    meta: String,
    price_label: String,
}

struct BasketLineView {
    key: String,
    qty_form: String,
    price_form: String,
    name: String,
    meta: String,
    quantity: String,
    unit_price: String,
    total_label: String,
    dec_id: String,
    dec_label: String,
    inc_id: String,
    inc_label: String,
    remove_id: String,
    remove_label: String,
}

struct QuickCashChip {
    raw: String,
    label: String,
}

#[derive(Template)]
#[template(
    source = r#"<div class="inline-flex items-center gap-2"><label for="{{ id }}" class="text-xs font-medium text-ink-muted">{{ label }}</label>{{ toggle }}</div>"#,
    ext = "html"
)]
struct LabeledToggle<'a> {
    id: &'a str,
    label: &'a str,
    toggle: Html,
}

#[derive(Template)]
#[template(path = "counter_tab.html")]
struct CounterTabTemplate<'a> {
    can_sell: bool,
    can_undo: bool,
    last_sale: Option<LastSaleView>,
    show_company_picker: bool,
    company_field: Field,
    search_field: Field,
    empty_products: Html,
    products: Vec<ProductCardView>,
    tax_toggle: Html,
    basket: Vec<BasketLineView>,
    currency_code: &'a str,
    subtotal_label: String,
    tax_label: String,
    total_label: String,
    payment_version: String,
    payment_open: bool,
    quick_cash: Vec<QuickCashChip>,
    payment_fields: Vec<Field>,
    change_preview: String,
    customer_open: bool,
    customer_summary: String,
    customer_picker: Html,
    reference_field: Field,
}

fn build_quick_cash_chips(total: Decimal, places: u32, currency: &str) -> Vec<QuickCashChip> {
    if total <= Decimal::ZERO {
        return Vec::new();
    }
    let mut amounts = vec![total];
    for step in [5_i64, 10, 20, 50, 100] {
        let denom = Decimal::from(step);
        let quotient = (total / denom).floor();
        let candidate = if quotient * denom >= total {
            quotient * denom
        } else {
            (quotient + Decimal::ONE) * denom
        };
        let rounded = bilibi_locale::round_money(candidate, places);
        if rounded > total && !amounts.contains(&rounded) {
            amounts.push(rounded);
        }
        if amounts.len() >= 4 {
            break;
        }
    }
    amounts
        .into_iter()
        .map(|amt| QuickCashChip {
            raw: amt.to_string(),
            label: format!("{} {currency}", bilibi_locale::money(amt, places)),
        })
        .collect()
}

pub(super) fn render_order_tabs(state: &DocState) -> Result<Html> {
    if state.kind != "order" || state.id.is_some() {
        return Ok(Html::EMPTY);
    }
    let mut q_orders = state.list.to_params();
    q_orders.remove("tab");
    let mut q_counter = state.list.to_params();
    q_counter.insert("tab".into(), "counter".into());
    let mut q_items = q_orders.clone();
    q_items.insert("tab".into(), "items".into());
    render(&Tabs {
        id: "sales-orders-tabs",
        label: "Sales order views",
        class: "",
        tabs: vec![
            Tab::patch(
                &params::address("/commerce/sales-orders", &q_orders),
                "Orders",
                state.counter.tab != "counter" && !state.by_item(),
            ),
            Tab::patch(
                &params::address("/commerce/sales-orders", &q_counter),
                "Counter",
                state.counter.tab == "counter",
            ),
            Tab::patch(
                &params::address("/commerce/sales-orders", &q_items),
                "Sales by item",
                state.by_item(),
            ),
        ],
    })
}

pub(super) fn render_counter_tab(state: &DocState) -> Result<Html> {
    let c = &state.counter;
    let can_sell = state.can_sell_at_counter();
    let places = c.places;
    let curr = c.currency_code.as_str();

    let last_sale = c.last_sale.as_ref().map(|last| LastSaleView {
        order_number: last.order_number.clone(),
        order_url: format!("/commerce/sales-orders/{}", last.order_id),
        receipt_url: last.receipt_url.clone(),
        total_label: last.total_label.clone(),
        payment_label: last.payment_label.clone(),
        change_label: last.change_label.clone(),
        undone: last.undone_return_id.is_some(),
        return_number: last.undone_return_number.clone(),
        return_url: last
            .undone_return_id
            .map(|id| format!("/commerce/sales-returns/{id}"))
            .unwrap_or_default(),
    });

    let real_companies: Vec<_> = state.companies.iter().filter(|co| co.id > 0).collect();
    let company_field = Field::in_form("form", "company_id")
        .label("Company")
        .kind(InputKind::Select)
        .value(c.company_id.map(|id| id.to_string()).unwrap_or_default())
        .options(
            real_companies
                .iter()
                .map(|co| Choice::new(&co.name, co.id.to_string()))
                .collect(),
        );

    let search_field = Field::in_form("form", "product_search")
        .label("Search products")
        .placeholder("Name or code…")
        .value(&c.search);

    let go_products = render(&Button {
        id: "counter-go-products",
        href: "/products",
        variant: ButtonVariant::Primary,
        body: Html::text("Go to products"),
        ..Button::default()
    })?;
    let empty_products = render(
        &EmptyState::missing(
            "No products found",
            if c.search.is_empty() {
                "Add a product and selling price to ring up counter sales."
            } else {
                "Clear the search or add the product in Products."
            },
        )
        .action(go_products),
    )?;

    let products: Vec<ProductCardView> = c
        .shelf
        .iter()
        .map(|item| {
            let mut meta_parts = vec![item.unit.clone()];
            if let Some(ref tc) = item.default_tax_code {
                meta_parts.push(tc.clone());
            }
            let price_label = match item.unit_price {
                Some(p) => format!("{} {curr}", bilibi_locale::unit_price(p, places)),
                None => "Set price".into(),
            };
            ProductCardView {
                id: item.id,
                name: item.name.clone(),
                meta: meta_parts.join(" · "),
                price_label,
            }
        })
        .collect();

    let tax_toggle = render(&LabeledToggle {
        id: "counter-prices-include-tax",
        label: "Prices include tax",
        toggle: render(&Toggle {
            on: c.prices_include_tax,
            label: "Prices include tax",
            id: "counter-prices-include-tax",
            event: "counter_toggle_tax",
            name: "",
            value: "",
            disabled: !can_sell,
        })?,
    })?;

    let mut complete = true;
    let basket: Vec<BasketLineView> = c
        .basket
        .iter()
        .map(|line| {
            let tax_note = match &line.tax_code {
                Some(code) => format!(" · {code} ({}%)", line.tax_rate.normalize()),
                None if line.tax_rate > Decimal::ZERO => {
                    format!(" · {}%", line.tax_rate.normalize())
                }
                None => String::new(),
            };
            let total_label = if line.parsed_quantity().is_none() {
                complete = false;
                "Check quantity".into()
            } else if line.parsed_price().is_none() {
                complete = false;
                "Check price".into()
            } else {
                format!("{} {curr}", bilibi_locale::money(line.total, places))
            };
            let key = &line.key;
            BasketLineView {
                key: key.clone(),
                qty_form: format!("counter-qty-form-{key}"),
                price_form: format!("counter-price-form-{key}"),
                name: line.name.clone(),
                meta: format!("per {}{tax_note}", line.unit),
                quantity: line.quantity_input.clone(),
                unit_price: line.price_input.clone(),
                total_label,
                dec_id: format!("counter-dec-{key}"),
                dec_label: format!("Decrease quantity for {}", line.name),
                inc_id: format!("counter-inc-{key}"),
                inc_label: format!("Increase quantity for {}", line.name),
                remove_id: format!("counter-rm-{key}"),
                remove_label: format!("Remove {}", line.name),
            }
        })
        .collect();

    let payment_fields = vec![
        Field::in_form("form", "cash_received")
            .label("Cash received")
            .value(&c.cash_received)
            .placeholder("Exact cash"),
        Field::in_form("form", "first_method")
            .label("First payment")
            .kind(InputKind::Select)
            .value(&c.first_method)
            .options(vec![
                Choice::new("Cash", "cash"),
                Choice::new("Card", "card"),
                Choice::new("QR", "qr"),
            ]),
        Field::in_form("form", "split_method")
            .label("Second payment")
            .kind(InputKind::Select)
            .value(&c.split_method)
            .options(vec![
                Choice::new("None", ""),
                Choice::new("Card", "card"),
                Choice::new("QR", "qr"),
                Choice::new("Cash", "cash"),
            ]),
        Field::in_form("form", "split_amount")
            .label("Second amount")
            .value(&c.split_amount),
        Field::in_form("form", "payment_ref")
            .label("Payment reference")
            .value(&c.payment_ref),
    ];

    let customer_summary = if c.customer_name.is_empty() {
        c.walk_in_label.clone()
    } else {
        c.customer_name.clone()
    };
    let reference_field = Field::in_form("form", "reference")
        .label("Reference")
        .value(&c.reference);

    let amount = |value| {
        if complete {
            format!("{} {curr}", bilibi_locale::money(value, places))
        } else {
            "—".into()
        }
    };
    render(&CounterTabTemplate {
        can_sell,
        can_undo: state.can_undo,
        last_sale,
        show_company_picker: real_companies.len() > 1,
        company_field,
        search_field,
        empty_products,
        products,
        tax_toggle,
        basket,
        currency_code: curr,
        subtotal_label: amount(c.subtotal),
        tax_label: amount(c.tax_total),
        total_label: amount(c.total),
        payment_version: c.payment_version(),
        payment_open: c.payment_open,
        quick_cash: if complete {
            build_quick_cash_chips(c.total, places, curr)
        } else {
            Vec::new()
        },
        payment_fields,
        change_preview: if complete {
            c.change_preview()
        } else {
            String::new()
        },
        customer_open: c.customer_open,
        customer_summary,
        customer_picker: c.customer_picker.clone(),
        reference_field,
    })
}

fn undo_eligible_at(history: &[serde_json::Value], record: &Record, now: jiff::Timestamp) -> bool {
    let just_created = history
        .first()
        .and_then(|entry| text(entry, "at").parse::<jiff::Timestamp>().ok())
        .is_some_and(|at| now.duration_since(at).as_secs() <= 300);
    if !just_created
        || record.kind != "order"
        || record.status != "confirmed"
        || record.undone_return_id.is_some()
        || crate::external::is_marked(record)
        || !record.is_counter_order()
    {
        return false;
    }
    record.facts["lines"].as_array().is_some_and(|lines| {
        !lines.is_empty()
            && lines.iter().all(|l| {
                let delivered = Decimal::from_str(text(l, "delivered")).unwrap_or(Decimal::ZERO);
                let returnable = Decimal::from_str(text(l, "returnable")).unwrap_or(Decimal::ZERO);
                delivered > Decimal::ZERO && returnable == delivered
            })
    })
}

pub(super) fn is_undo_eligible(state: &DocState, record: &Record) -> bool {
    undo_eligible_at(&state.history, record, jiff::Timestamp::now())
}

pub(super) fn render_undo_header_action(state: &DocState, record: &Record) -> Result<Html> {
    if !state.can_undo || !is_undo_eligible(state, record) {
        return Ok(Html::EMPTY);
    }
    render(&Button {
        id: "counter-order-undo",
        button_type: "button",
        event: "undo_counter_sale",
        working: "Undoing…",
        body: Html::text("Undo sale"),
        ..Button::default()
    })
}

pub(super) fn order_detail_facts(record: &Record, framed: bool) -> Result<Vec<Fact<'static>>> {
    let mut out = Vec::new();
    if record.kind != "order" {
        return Ok(out);
    }
    if record.is_counter_order() {
        if record.facts.get("prices_include_tax") == Some(&serde_json::Value::Bool(true)) {
            out.push(Fact {
                title: "Pricing",
                id: "prices_include_tax",
                value: Html::text("Tax-inclusive"),
            });
        }
        let payment = text(&record.facts, "payment_summary");
        if !payment.is_empty() {
            out.push(Fact {
                title: "Payment",
                id: "payment_summary",
                value: Html::text(payment),
            });
        }
        if let Ok(change) = Decimal::from_str(text(&record.facts, "change_due")) {
            if change > Decimal::ZERO {
                let curr = text(&record.facts, "currency_code");
                out.push(Fact {
                    title: "Received before change",
                    id: "tendered_total",
                    value: Html::text(&format!(
                        "{} {curr}",
                        format_money(text(&record.facts, "tendered_total"))
                    )),
                });
                out.push(Fact {
                    title: "Change",
                    id: "change_due",
                    value: Html::text(&format!(
                        "{} {curr}",
                        format_money(text(&record.facts, "change_due"))
                    )),
                });
            }
        }
    }
    if let Some(return_id) = record.undone_return_id {
        let num = record
            .undone_return_number
            .as_deref()
            .filter(|s| !s.is_empty())
            .map(|n| format!("Return #{n}"))
            .unwrap_or_else(|| format!("Return #{return_id}"));
        let href = format!("/commerce/sales-returns/{return_id}");
        let link = render(&RecordLink {
            workspace: framed,
            kind: MODULE,
            record_id: &return_id.to_string(),
            href: &href,
            class: "",
            body: Html::text(&num),
        })?;
        out.push(Fact {
            title: "Undone by",
            id: "undone_return",
            value: link,
        });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn counter_order() -> Record {
        Record {
            id: 10,
            revision: 2,
            company_id: 1,
            kind: "order".into(),
            code: "10".into(),
            status: "confirmed".into(),
            facts: json!({
                "counter_sale": true,
                "lines": [{ "delivered": "2", "returnable": "2" }]
            }),
            shipping: json!({}),
            custom_fields: json!({}),
            external_source: None,
            external_reference: None,
            external_on: None,
            undone_return_id: None,
            undone_return_number: None,
        }
    }

    #[test]
    fn undo_eligibility_keeps_five_minute_window_and_checks() {
        let created = "2026-12-28T02:00:00Z".parse::<jiff::Timestamp>().unwrap();
        let history = vec![json!({ "at": created.to_string() })];
        let at_limit = jiff::Timestamp::from_second(created.as_second() + 300).unwrap();
        let past_limit = jiff::Timestamp::from_second(created.as_second() + 301).unwrap();

        let order = counter_order();
        assert!(undo_eligible_at(&history, &order, at_limit));
        assert!(!undo_eligible_at(&history, &order, past_limit));
        assert!(!undo_eligible_at(&[], &order, at_limit));

        let mut ordinary = counter_order();
        ordinary.facts["counter_sale"] = json!(false);
        assert!(!undo_eligible_at(&history, &ordinary, at_limit));

        let mut undone = counter_order();
        undone.undone_return_id = Some(99);
        assert!(!undo_eligible_at(&history, &undone, at_limit));

        let mut external = counter_order();
        external.external_source = Some("erp".into());
        assert!(!undo_eligible_at(&history, &external, at_limit));

        let mut returned = counter_order();
        returned.facts["lines"][0]["returnable"] = json!("1");
        assert!(!undo_eligible_at(&history, &returned, at_limit));
    }
}
