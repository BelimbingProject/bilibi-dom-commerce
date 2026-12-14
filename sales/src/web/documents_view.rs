//! Rendering for quotations, sales orders, delivery orders and sales returns.
use super::{
    documents::DocState,
    documents_facts::{
        create_fields, draft_line_fields, format_date, line_fields, render_detail_facts,
        render_shipping_facts, shipping_create_fields,
    },
    header_action_slot, path_for_kind, render, title_for_kind,
};
use crate::{prepare::text, MODULE};
use askama::Template;
use bilibi_database::Result;
use bilibi_datetime::{Format, Precision};
use bilibi_ui::*;
use rust_decimal::Decimal;
use std::str::FromStr;

bilibi_ui::record_fields! {
    "commerce/sales",
    mod doc_fields {
        PRICE_ON: bilibi_ui::RecordField::new("price_on", "Pricing date", bilibi_ui::RecordFieldType::Date),
        ORDER: bilibi_ui::RecordField::new("order_number", "Sales order number", bilibi_ui::RecordFieldType::String).slot("order"),
        PACKING_LIST: bilibi_ui::RecordField::new("packing_number", "Packing list", bilibi_ui::RecordFieldType::String),
        CODE: bilibi_ui::RecordField::new("code", "Number", bilibi_ui::RecordFieldType::String),
        CUSTOMER: bilibi_ui::RecordField::new("customer_code", "Customer", bilibi_ui::RecordFieldType::String).slot("customer"),
        CONTACT_NAME: bilibi_ui::RecordField::new("contact_name", "Contact", bilibi_ui::RecordFieldType::String),
        CURRENCY: bilibi_ui::RecordField::new("currency_code", "Currency", bilibi_ui::RecordFieldType::String),
        INCOTERM: bilibi_ui::RecordField::new("incoterm_code", "Incoterm", bilibi_ui::RecordFieldType::String),
        PAYMENT_TERM: bilibi_ui::RecordField::new("payment_term_code", "Payment term", bilibi_ui::RecordFieldType::String),
        REFERENCE: bilibi_ui::RecordField::new("reference", "Reference", bilibi_ui::RecordFieldType::String),
        EXPIRY: bilibi_ui::RecordField::new("valid_until", "Valid until", bilibi_ui::RecordFieldType::Date),
        NET: bilibi_ui::RecordField::new("subtotal", "Subtotal", bilibi_ui::RecordFieldType::Decimal),
        TAX: bilibi_ui::RecordField::new("tax_total", "Tax", bilibi_ui::RecordFieldType::Decimal),
        TOTAL: bilibi_ui::RecordField::new("total", "Total", bilibi_ui::RecordFieldType::Decimal),
        STATUS: bilibi_ui::RecordField::new("status", "Status", bilibi_ui::RecordFieldType::String)
    }
}

pub(super) fn document_fields() -> &'static [RecordField] {
    doc_fields::ALL
}

#[derive(Template)]
#[template(
    source = r#"<div data-print-hide class="mb-3 flex flex-wrap items-center justify-between gap-2"><span class="text-xs text-ink-muted">Print preview</span><div class="flex items-center gap-1.5"><button type="button" data-print-button class="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-md bg-action px-3 text-xs font-medium text-action-ink hover:opacity-90">Print</button><button type="button" data-event="close_preview" title="Close preview" aria-label="Close preview" class="inline-flex size-8 cursor-pointer items-center justify-center rounded-md border border-line bg-surface text-ink-muted hover:bg-surface-muted hover:text-ink"><svg class="size-4" viewBox="0 0 20 20" fill="none" stroke="currentColor" stroke-width="1.75" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M5 5l10 10M15 5L5 15"/></svg></button></div></div><article data-print-sheet class="mx-auto max-w-3xl rounded-md border border-line bg-white p-8 text-neutral-900 shadow-sm"><div class="flex flex-wrap items-start justify-between gap-6 border-b border-neutral-200 pb-6"><div><p class="text-base font-semibold text-neutral-900">{{ company_name }}</p></div><div class="text-right"><h2 class="text-xl font-semibold tracking-tight text-neutral-900">{{ doc_title }}</h2></div></div><dl class="mt-6 grid grid-cols-2 gap-4 text-sm sm:grid-cols-4"><div><dt class="text-xs text-neutral-500">Customer</dt><dd class="mt-0.5 font-medium text-neutral-900">{{ customer_name }}{% if !customer_code.is_empty() %} <span class="font-normal italic text-neutral-500">{{ customer_code }}</span>{% endif %}</dd></div>{% if !reference.is_empty() %}<div><dt class="text-xs text-neutral-500">Reference</dt><dd class="mt-0.5 text-neutral-900">{{ reference }}</dd></div>{% endif %}{% if !price_on.is_empty() %}<div><dt class="text-xs text-neutral-500">Date</dt><dd class="mt-0.5 tabular-nums text-neutral-900">{{ price_on }}</dd></div>{% endif %}{% if !valid_until.is_empty() %}<div><dt class="text-xs text-neutral-500">Valid until</dt><dd class="mt-0.5 tabular-nums text-neutral-900">{{ valid_until }}</dd></div>{% endif %}</dl><table class="mt-6 w-full border-collapse text-sm"><thead><tr class="border-y border-neutral-300 text-xs font-medium text-neutral-600"><th class="py-2 pr-3 text-left">#</th><th class="py-2 pr-3 text-left">Description</th><th class="py-2 px-2 text-right">Qty</th><th class="py-2 px-2 text-left">Unit</th><th class="py-2 px-2 text-right">Unit price</th><th class="py-2 px-2 text-right">Tax</th><th class="py-2 pl-2 text-right">Total</th></tr></thead><tbody class="divide-y divide-neutral-200">{% for line in lines %}<tr><td class="py-2.5 pr-3 align-top tabular-nums text-neutral-500">{{ loop.index }}</td><td class="py-2.5 pr-3 align-top whitespace-pre-wrap text-neutral-900">{{ line.description }}</td><td class="py-2.5 px-2 align-top text-right tabular-nums text-neutral-900">{{ line.qty }}</td><td class="py-2.5 px-2 align-top text-neutral-600">{{ line.unit }}</td><td class="py-2.5 px-2 align-top text-right tabular-nums text-neutral-900">{{ line.unit_price }}</td><td class="py-2.5 px-2 align-top text-right tabular-nums text-neutral-600">{{ line.tax }}</td><td class="py-2.5 pl-2 align-top text-right tabular-nums font-medium text-neutral-900">{{ line.total }}</td></tr>{% endfor %}</tbody></table><div class="mt-6 flex justify-end"><dl class="min-w-60 space-y-1.5 text-sm"><div class="flex justify-between gap-6 text-neutral-600"><dt>Subtotal</dt><dd class="tabular-nums">{{ subtotal }}</dd></div><div class="flex justify-between gap-6 text-neutral-600"><dt>Tax</dt><dd class="tabular-nums">{{ tax_total }}</dd></div><div class="flex justify-between gap-6 border-t border-neutral-300 pt-2 text-base font-semibold text-neutral-900"><dt>Total</dt><dd class="tabular-nums">{% if !currency.is_empty() %}{{ currency }} {% endif %}{{ grand_total }}</dd></div></dl></div></article>"#,
    ext = "html"
)]
struct DocumentPreview {
    company_name: String,
    doc_title: String,
    customer_name: String,
    customer_code: String,
    reference: String,
    price_on: String,
    valid_until: String,
    currency: String,
    lines: Vec<PreviewLine>,
    subtotal: String,
    tax_total: String,
    grand_total: String,
}

struct PreviewLine {
    description: String,
    qty: String,
    unit: String,
    unit_price: String,
    tax: String,
    total: String,
}

#[derive(Template)]
#[template(
    source = r#"{% if !name.is_empty() %}{{ name }} <span class="italic text-ink-muted">{{ code }}</span>{% else %}{{ code }}{% endif %}"#,
    ext = "html"
)]
struct CustomerCell<'a> {
    name: &'a str,
    code: &'a str,
}

fn format_status(status: &str) -> String {
    let mut chars = status.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

fn format_money(raw: &str) -> String {
    Decimal::from_str(raw.trim())
        .map(|amount| bilibi_locale::money(amount, 2))
        .unwrap_or_else(|_| raw.to_owned())
}

pub(super) fn render_view(state: &DocState) -> Result<Html> {
    let mut flash = NO_FLASH;
    if let Some((kind, msg)) = &state.flash {
        match kind {
            StatusKind::Success => flash.success = msg,
            _ => flash.error = msg,
        }
    }
    let mut body = Html::EMPTY;
    let mut detail = Html::EMPTY;
    let mut shipping_html = Html::EMPTY;
    let mut custom_html = Html::EMPTY;
    let mut history = Html::EMPTY;
    let mut can_edit_draft_lines = false;
    let mut return_link = String::new();

    if let Some(record) = &state.record {
        detail = render_detail_facts(state, record)?;
        shipping_html = render_shipping_facts(state, record)?;
        if !state.detail_custom_facts.is_empty() {
            let items = state
                .detail_custom_facts
                .iter()
                .map(|(title, id, val)| Fact {
                    title,
                    id,
                    value: val.clone(),
                })
                .collect();
            custom_html = render(&Facts {
                id: "custom-facts",
                items,
            })?;
        }
        can_edit_draft_lines =
            state.manage && record.status == "draft" && matches!(state.kind, "quotation" | "order");

        if record.kind == "order" && record.status == "confirmed" {
            let has_returnable = record.facts["lines"].as_array().is_some_and(|lines| {
                lines.iter().any(|l| {
                    Decimal::from_str(text(l, "returnable")).is_ok_and(|q| q > Decimal::ZERO)
                })
            });
            if has_returnable {
                return_link = format!("/commerce/sales-returns?order_number={}", record.code);
            }
        }

        if let Some(lines) = record.facts["lines"].as_array() {
            if matches!(state.kind, "quotation" | "order")
                && (can_edit_draft_lines || state.kind == "quotation")
            {
                let columns = vec![
                    WorksheetColumn::text("description", "Description")
                        .width("min-w-56")
                        .placeholder("Type item or paste rows from Excel…")
                        .multiline(),
                    WorksheetColumn::number("quantity", "Qty")
                        .width("w-24")
                        .default_value("1"),
                    WorksheetColumn::text("unit", "Unit")
                        .width("w-24")
                        .placeholder("unit")
                        .default_value("unit"),
                    WorksheetColumn::number("unit_price", "Unit price")
                        .width("w-28")
                        .default_value("0.00"),
                    WorksheetColumn::text("tax_code", "Tax code")
                        .width("w-24")
                        .placeholder("NONE")
                        .default_value("NONE"),
                    WorksheetColumn::number("tax_rate", "Tax %")
                        .width("w-20")
                        .default_value("0"),
                    WorksheetColumn::computed(
                        "tax_total",
                        "Tax",
                        "quantity * unit_price * tax_rate / 100",
                    )
                    .width("w-24"),
                    WorksheetColumn::computed(
                        "total",
                        "Total",
                        "quantity * unit_price * (1 + tax_rate / 100)",
                    )
                    .width("w-28"),
                ];
                let rows = lines
                    .iter()
                    .map(|l| {
                        WorksheetRow::new()
                            .cell("description", text(l, "description"))
                            .cell("quantity", text(l, "quantity"))
                            .cell("unit", text(l, "unit"))
                            .cell("unit_price", text(l, "unit_price"))
                            .cell("tax_code", text(l, "tax_code"))
                            .cell("tax_rate", text(l, "tax_rate"))
                            .cell("tax_total", text(l, "tax_total"))
                            .cell("total", text(l, "total"))
                    })
                    .collect();
                let summary = vec![
                    WorksheetSummaryRow::new(
                        "subtotal",
                        "Subtotal",
                        text(&record.facts, "subtotal"),
                        "quantity * unit_price",
                    ),
                    WorksheetSummaryRow::new(
                        "tax_total",
                        "Tax",
                        text(&record.facts, "tax_total"),
                        "tax_total",
                    ),
                    WorksheetSummaryRow::new(
                        "total",
                        "Total",
                        text(&record.facts, "total"),
                        "total",
                    )
                    .emphasize(),
                ];
                let grid = Worksheet::new("document-lines", "save_grid_lines", columns, rows)
                    .summary(summary)
                    .currency(text(&record.facts, "currency_code"))
                    .readonly(!can_edit_draft_lines)
                    .min_rows(1);
                body = render(&grid)?;
            } else {
                let columns = if state.kind == "delivery" {
                    vec![
                        ("description", "Description"),
                        ("ordered_quantity", "Ordered"),
                        ("quantity", "Delivery quantity"),
                        ("unit", "Unit"),
                    ]
                } else if state.kind == "return" {
                    vec![
                        ("description", "Description"),
                        ("delivered_quantity", "Delivered"),
                        ("quantity", "Return quantity"),
                        ("unit", "Unit"),
                        ("unit_price", "Unit price"),
                        ("total", "Total"),
                    ]
                } else {
                    vec![
                        ("description", "Description"),
                        ("quantity", "Ordered"),
                        ("delivered", "Delivered"),
                        ("remaining", "Remaining"),
                        ("available", "Available"),
                        ("returned", "Returned"),
                        ("returnable", "Returnable"),
                        ("unit", "Unit"),
                        ("unit_price", "Unit price"),
                        ("total", "Total"),
                    ]
                };
                let mut table = FlexTable::new(
                    "document-lines",
                    columns
                        .iter()
                        .map(|(k, l)| FlexColumn::new(k, k, l))
                        .collect(),
                    lines
                        .iter()
                        .enumerate()
                        .map(|(i, l)| {
                            let mut row = FlexRow::new(i.to_string());
                            for (k, _) in &columns {
                                row = row.slot(k, Html::text(text(l, k)));
                            }
                            Ok(row)
                        })
                        .collect::<Result<Vec<_>>>()?,
                );
                table.caption = "Lines";
                body = render(&table)?;
            }
        }
        if !state.history.is_empty() {
            history = render(&History {
                rows: state
                    .history
                    .iter()
                    .map(|h| {
                        let at = text(h, "at")
                            .parse::<jiff::Timestamp>()
                            .map(|at| {
                                state
                                    .display
                                    .render(at, Format::DateTime, Precision::Second)
                                    .text
                            })
                            .unwrap_or_default();
                        HistoryRow {
                            at,
                            from: text(h, "from").into(),
                            to: text(h, "to").into(),
                            user: h["user_id"].to_string(),
                            impersonator: h["impersonator_id"]
                                .as_i64()
                                .map(|i| i.to_string())
                                .unwrap_or_default(),
                            reason: text(h, "reason").into(),
                        }
                    })
                    .collect(),
            })?;
        }
    } else {
        let rows = state
            .rows
            .iter()
            .map(|r| {
                let company_name = state
                    .companies
                    .iter()
                    .find(|company| company.id == r.company_id)
                    .map(|company| company.name.as_str())
                    .unwrap_or("");
                let customer_code = text(&r.facts, "customer_code");
                let customer_name = state
                    .customer_names
                    .get(customer_code)
                    .map(String::as_str)
                    .unwrap_or("");
                let href = format!("{}/{}", path_for_kind(state.kind), r.id);
                let mut row = FlexRow::new(r.id.to_string())
                    .slot(
                        "customer",
                        render(&RecordLink {
                            workspace: state.framed,
                            kind: MODULE,
                            record_id: &r.id.to_string(),
                            href: &href,
                            class: "",
                            body: render(&CustomerCell {
                                name: customer_name,
                                code: customer_code,
                            })?,
                        })?,
                    )
                    .slot("company", Html::text(company_name))
                    .slot(
                        "code",
                        render(&RecordLink {
                            workspace: state.framed,
                            kind: MODULE,
                            record_id: &r.id.to_string(),
                            href: &href,
                            class: "",
                            body: Html::text(&r.code),
                        })?,
                    );
                let packing = super::documents_facts::format_packing_label(&r.facts);
                let subtotal = format_money(text(&r.facts, "subtotal"));
                let tax_total = format_money(text(&r.facts, "tax_total"));
                let status_label = format_status(&r.status);
                for (key, value) in [
                    ("order", text(&r.facts, "order_number")),
                    ("packing_number", packing.as_str()),
                    ("currency_code", text(&r.facts, "currency_code")),
                    ("incoterm_code", text(&r.facts, "incoterm_code")),
                    ("payment_term_code", text(&r.facts, "payment_term_code")),
                    ("price_on", &format_date(state, text(&r.facts, "price_on"))),
                    ("reference", text(&r.facts, "reference")),
                    (
                        "valid_until",
                        &format_date(state, text(&r.facts, "valid_until")),
                    ),
                    ("subtotal", subtotal.as_str()),
                    ("tax_total", tax_total.as_str()),
                    ("contact_name", text(&r.facts, "contact_name")),
                    ("status", status_label.as_str()),
                ] {
                    row = row.slot(key, Html::text(value));
                }
                row = row.slot(
                    "total",
                    Html::text(&format!(
                        "{} {}",
                        format_money(text(&r.facts, "total")),
                        text(&r.facts, "currency_code")
                    )),
                );
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut table = state.columns.flex_table("commerce-table", rows);
        table.event = "grid";
        table.caption = title_for_kind(state.kind);
        table.framed = false;
        if state.rows.is_empty() {
            table.empty = Some(TableEmpty::State(EmptyState::missing(
                "No records here",
                "Create a record or change the filters.",
            )));
        }
        body = render(&table)?;
    }

    let search_placeholder = match state.kind {
        "delivery" => "Search number, customer, or packing no…",
        _ => "Search number, customer, or reference…",
    };
    let mut controls = vec![ToolbarControl::search(
        "commerce-search",
        "search",
        "Search",
        &state.list.search,
        search_placeholder,
    )];
    {
        let statuses: &[(&str, &str)] = match state.kind {
            "quotation" => &[
                ("", "All statuses"),
                ("draft", "Draft"),
                ("sent", "Sent"),
                ("accepted", "Accepted"),
                ("rejected", "Rejected"),
                ("expired", "Expired"),
            ],
            "delivery" => &[
                ("", "All statuses"),
                ("draft", "Draft"),
                ("shipped", "Shipped"),
                ("delivered", "Delivered"),
                ("cancelled", "Cancelled"),
            ],
            "return" => &[
                ("", "All statuses"),
                ("draft", "Draft"),
                ("received", "Received"),
                ("cancelled", "Cancelled"),
            ],
            _ => &[
                ("", "All statuses"),
                ("draft", "Draft"),
                ("confirmed", "Confirmed"),
                ("cancelled", "Cancelled"),
            ],
        };
        let real_companies: Vec<_> = state
            .companies
            .iter()
            .filter(|company| company.id > 0)
            .collect();
        if real_companies.len() > 1 {
            controls.push(ToolbarControl::multi_select(
                MultiSelect::in_form(list_state::FILTERS_FORM, "company")
                    .id("commerce-company")
                    .label("Companies")
                    .placeholder("All companies")
                    .selection_label(":count company|:count companies")
                    .searchable()
                    .options(
                        real_companies
                            .iter()
                            .map(|company| Choice::new(&company.name, company.id.to_string()))
                            .collect(),
                    )
                    .values(state.selected_companies()),
            ));
        }
        controls.push(ToolbarControl::select(
            "commerce-status",
            "status",
            "Status",
            state.list.filters.get("status").map_or("", String::as_str),
            statuses
                .iter()
                .map(|(value, label)| Choice::new(*label, *value))
                .collect(),
        ));
    }
    let toolbar = render(&FilterToolbar::new("commerce-filters", controls))?;
    let pagination = render(&Pagination::new(
        "commerce-pages",
        PageCounts::new(state.list.page, state.list.page_size, state.total),
        &[25, 50, 100],
    ))?;

    let action_options = match state.kind {
        "quotation" => match state.record.as_ref().map(|r| r.status.as_str()) {
            Some("draft") => vec!["sent"],
            Some("sent") => vec!["accepted", "rejected", "expired"],
            _ => vec![],
        },
        "delivery" => match state.record.as_ref().map(|r| r.status.as_str()) {
            Some("draft") => vec!["shipped", "cancelled"],
            Some("shipped") => vec!["delivered", "cancelled"],
            _ => vec![],
        },
        "return" => match state.record.as_ref().map(|r| r.status.as_str()) {
            Some("draft") => vec!["received", "cancelled"],
            _ => vec![],
        },
        _ => match state.record.as_ref().map(|r| r.status.as_str()) {
            Some("draft") => {
                if state.confirm {
                    vec!["confirmed", "cancelled"]
                } else {
                    vec!["cancelled"]
                }
            }
            Some("confirmed") => vec!["cancelled"],
            _ => vec![],
        },
    };
    let action_fields = vec![
        Field::in_form("form", "status")
            .label("New status")
            .required()
            .kind(InputKind::Select)
            .options(action_options.iter().map(|s| Choice::new(*s, *s)).collect()),
        Field::in_form("form", "reason").label("Reason").hint(
            "Required when rejecting a quotation or cancelling an order, delivery or return.",
        ),
    ];
    let confirmation = if let Some((_, _, input)) = &state.pending {
        render(&ConfirmDialog {
            id: "commerce-confirm",
            consequence: "Change this record?",
            detail: &format!(
                "Set status to {}. {}",
                text(input, "status"),
                match text(input, "status") {
                    "confirmed" => "Finance can use this confirmed order to prepare an invoice.",
                    "received" => "Receiving this return publishes the return event for stock and credit notes.",
                    _ => "The change stays in the status history.",
                }
            ),
            confirm: "Confirm",
            working: "Saving…",
            confirm_event: "confirm_action",
            cancel_event: "close",
        })?
    } else {
        Html::EMPTY
    };

    let shipping_fields = shipping_create_fields(state);
    let shipping_open = state.errors.keys().any(|k| {
        matches!(
            k.as_str(),
            "container_type"
                | "container_count"
                | "vessel_voyage"
                | "seal_number"
                | "port_of_loading"
                | "port_of_discharge"
                | "etd"
                | "eta"
                | "shipping"
        )
    });

    let action_slot = header_action_slot(state.kind);
    let mut header_panels = Html::EMPTY;
    let mut bottom_panel_ids: Vec<&str> = Vec::new();
    for panel in &state.panels {
        if panel.slot == action_slot {
            header_panels.push(&render(&LivePanelAnchor { id: &panel.spec.id })?);
        } else {
            bottom_panel_ids.push(&panel.spec.id);
        }
    }
    let bottom_panels = if bottom_panel_ids.is_empty() {
        Html::EMPTY
    } else {
        render(&LivePanelStack {
            parts: &[],
            panel_ids: &bottom_panel_ids,
        })?
    };

    let mut header_actions = Html::EMPTY;
    let mut preview_html = Html::EMPTY;
    if let Some(ref record) = state.record {
        let back_title = match state.kind {
            "quotation" => "Back to quotations",
            "delivery" => "Back to delivery orders",
            "return" => "Back to sales returns",
            _ => "Back to sales orders",
        };
        if state.previewing {
            let company_name = state
                .companies
                .iter()
                .find(|c| c.id == record.company_id)
                .map(|c| c.name.clone())
                .unwrap_or_default();
            let customer_code = text(&record.facts, "customer_code").to_owned();
            let customer_name = state
                .customer_names
                .get(&customer_code)
                .cloned()
                .unwrap_or_default();
            let lines = record.facts["lines"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|l| PreviewLine {
                            description: text(l, "description").to_owned(),
                            qty: text(l, "quantity").to_owned(),
                            unit: text(l, "unit").to_owned(),
                            unit_price: format_money(text(l, "unit_price")),
                            tax: format_money(text(l, "tax_total")),
                            total: format_money(text(l, "total")),
                        })
                        .collect()
                })
                .unwrap_or_default();
            preview_html = render(&DocumentPreview {
                company_name,
                doc_title: state.heading(),
                customer_name,
                customer_code,
                reference: text(&record.facts, "reference").to_owned(),
                price_on: format_date(state, text(&record.facts, "price_on")),
                valid_until: format_date(state, text(&record.facts, "valid_until")),
                currency: text(&record.facts, "currency_code").to_owned(),
                lines,
                subtotal: format_money(text(&record.facts, "subtotal")),
                tax_total: format_money(text(&record.facts, "tax_total")),
                grand_total: format_money(text(&record.facts, "total")),
            })?;
        } else {
            header_actions.push(&render(&Button {
                id: "commerce-preview",
                event: "open_preview",
                body: Html::text("Preview"),
                ..Button::default()
            })?);
        }
        header_actions.push(&render(&BackLink {
            id: "commerce-back",
            href: path_for_kind(state.kind),
            title: back_title,
            ..BackLink::default()
        })?);
    }

    render(&View {
        variant: if state.id.is_some() {
            PageVariant::Detail
        } else {
            PageVariant::List
        },
        create_title: match state.kind {
            "quotation" => "New quotation",
            "delivery" => "New delivery order",
            "return" => "New sales return",
            _ => "New sales order",
        },
        create_event: match state.kind {
            "quotation" => "create_quotation",
            "delivery" => "create_delivery",
            "return" => "create_return",
            _ => "create_order",
        },
        status_event: match state.kind {
            "quotation" => "quotation_transition",
            "delivery" => "delivery_transition",
            "return" => "return_transition",
            _ => "order_transition",
        },
        heading: state.heading(),
        header_actions,
        previewing: state.previewing,
        preview_html,
        kind: state.kind,
        delivery_link: state
            .record
            .as_ref()
            .filter(|r| r.kind == "order" && r.status == "confirmed")
            .map(|r| format!("/commerce/delivery-orders?order_number={}", r.code))
            .unwrap_or_default(),
        return_link,
        source_loaded: state.source.is_some(),
        record_id: state.id.map(|id| id.to_string()).unwrap_or_default(),
        is_detail: state.id.is_some(),
        manage: state.manage,
        editing: state.editing,
        can_edit_draft_lines,
        editing_line: state.editing_line.is_some(),
        draft_line_title: if state.editing_line == Some(usize::MAX) {
            "Add line"
        } else {
            "Edit line"
        },
        line_picker: state.line_picker.clone(),
        draft_line_fields: draft_line_fields(state),
        line_errors: state.line_errors.values().flatten().cloned().collect(),
        flash,
        fields: create_fields(state),
        contact_picker: state.contact_picker.clone(),
        currency: Combobox::new("form-currency_code", "form[currency_code]")
            .label("Currency")
            .options(state.currency_choices.clone())
            .value(state.form.get("currency_code").cloned().unwrap_or_default())
            .errors(
                state
                    .errors
                    .get("currency_code")
                    .cloned()
                    .unwrap_or_default(),
            ),
        incoterm: Combobox::new("form-incoterm_code", "form[incoterm_code]")
            .label("Incoterm (optional)")
            .options(state.incoterm_choices.clone())
            .value(state.form.get("incoterm_code").cloned().unwrap_or_default())
            .errors(
                state
                    .errors
                    .get("incoterm_code")
                    .cloned()
                    .unwrap_or_default(),
            ),
        payment_term: Combobox::new("form-payment_term_code", "form[payment_term_code]")
            .label("Payment term (optional)")
            .options(state.payment_term_choices.clone())
            .value(
                state
                    .form
                    .get("payment_term_code")
                    .cloned()
                    .unwrap_or_default(),
            )
            .errors(
                state
                    .errors
                    .get("payment_term_code")
                    .cloned()
                    .unwrap_or_default(),
            ),
        shipping_fields,
        shipping_open,
        custom_controls: state.create_custom_html.clone(),
        lines: line_fields(state),
        pickers: state.pickers.clone(),
        line_description: match state.kind {
            "delivery" => "Choose the quantity for this delivery.",
            "return" => "Choose the quantity to return from delivered lines.",
            _ => "Choose a product or type a description. Customer price tiers prefill unit prices when available and stay editable.",
        },
        line_count: state.line_count,
        body,
        detail,
        shipping_html,
        custom_html,
        history,
        toolbar,
        pagination,
        action_fields,
        actions: state.manage && !action_options.is_empty(),
        confirmation,
        header_panels,
        bottom_panels,
        errors: state.errors.values().flatten().cloned().collect(),
    })
    .map(|html| state.drop_zone(html))
}

#[derive(Template)]
#[template(path = "sales.html")]
struct View<'a> {
    variant: PageVariant,
    create_title: &'a str,
    create_event: &'a str,
    status_event: &'a str,
    heading: String,
    header_actions: Html,
    previewing: bool,
    preview_html: Html,
    kind: &'a str,
    record_id: String,
    delivery_link: String,
    return_link: String,
    source_loaded: bool,
    is_detail: bool,
    manage: bool,
    editing: bool,
    can_edit_draft_lines: bool,
    editing_line: bool,
    draft_line_title: &'a str,
    line_picker: Html,
    draft_line_fields: Vec<Field>,
    line_errors: Vec<String>,
    flash: FlashMap<'a>,
    fields: Vec<Field>,
    contact_picker: Html,
    currency: Combobox,
    incoterm: Combobox,
    payment_term: Combobox,
    shipping_fields: Vec<Field>,
    shipping_open: bool,
    custom_controls: Vec<Html>,
    lines: Vec<Vec<Field>>,
    pickers: Vec<Html>,
    line_count: usize,
    line_description: &'a str,
    body: Html,
    detail: Html,
    shipping_html: Html,
    custom_html: Html,
    history: Html,
    toolbar: Html,
    pagination: Html,
    action_fields: Vec<Field>,
    actions: bool,
    confirmation: Html,
    header_panels: Html,
    bottom_panels: Html,
    errors: Vec<String>,
}

#[derive(Template)]
#[template(path = "history.html")]
struct History {
    rows: Vec<HistoryRow>,
}
struct HistoryRow {
    at: String,
    from: String,
    to: String,
    user: String,
    impersonator: String,
    reason: String,
}

#[derive(Template)]
#[template(path = "cluster.html")]
struct Cluster {
    parts: Vec<Html>,
}
