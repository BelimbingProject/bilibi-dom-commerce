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
        CUSTOMER: bilibi_ui::RecordField::new("customer_code", "Customer code", bilibi_ui::RecordFieldType::String).slot("customer"),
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
            let mut columns = if state.kind == "delivery" {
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
            } else if state.kind == "order" {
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
            } else {
                vec![
                    ("description", "Description"),
                    ("quantity", "Quantity"),
                    ("unit", "Unit"),
                    ("unit_price", "Unit price"),
                    ("tax_code", "Tax code"),
                    ("tax_total", "Tax"),
                    ("total", "Total"),
                ]
            };
            if can_edit_draft_lines {
                columns.push(("actions", "Actions"));
            }
            let line_count = lines.len();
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
                            if *k != "actions" {
                                row = row.slot(k, Html::text(text(l, k)));
                            }
                        }
                        if can_edit_draft_lines {
                            let idx_str = i.to_string();
                            let edit_id = format!("edit-line-{i}");
                            let mut edit_btn = IconButton::new("edit", "Edit line");
                            edit_btn.id = &edit_id;
                            edit_btn.event = "edit_line";
                            edit_btn.name = "value";
                            edit_btn.value = &idx_str;
                            let rm_id = format!("remove-line-{i}");
                            let mut rm_btn = IconButton::new("delete", "Remove line");
                            rm_btn.id = &rm_id;
                            rm_btn.kind = IconKind::Danger;
                            rm_btn.event = "remove_line";
                            rm_btn.name = "value";
                            rm_btn.value = &idx_str;
                            rm_btn.disabled = line_count <= 1;
                            let cell = render(&Cluster {
                                parts: vec![render(&edit_btn)?, render(&rm_btn)?],
                            })?;
                            row = row.slot("actions", cell);
                        }
                        Ok(row)
                    })
                    .collect::<Result<Vec<_>>>()?,
            );
            table.caption = "Lines";
            body = render(&table)?;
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
                            user: text(h, "user_label").into(),
                            impersonator: text(h, "impersonator_label").into(),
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
                let mut row = FlexRow::new(r.id.to_string())
                    .slot("company", Html::text(company_name))
                    .slot(
                        "code",
                        render(&RecordLink {
                            workspace: state.framed,
                            kind: MODULE,
                            record_id: &r.id.to_string(),
                            href: &format!("{}/{}", path_for_kind(state.kind), r.id),
                            class: "",
                            body: Html::text(&r.code),
                        })?,
                    );
                let packing = super::documents_facts::format_packing_label(&r.facts);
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
                    ("subtotal", text(&r.facts, "subtotal")),
                    ("tax_total", text(&r.facts, "tax_total")),
                    ("customer", text(&r.facts, "customer_code")),
                    ("status", &r.status),
                ] {
                    row = row.slot(key, Html::text(value));
                }
                row = row.slot(
                    "total",
                    Html::text(&format!(
                        "{} {}",
                        text(&r.facts, "total"),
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

    let mut controls = vec![ToolbarControl::search(
        "commerce-search",
        "search",
        "Search",
        &state.list.search,
        "Code or customer code",
    )];
    {
        let statuses: &[&str] = match state.kind {
            "quotation" => &["", "draft", "sent", "accepted", "rejected", "expired"],
            "delivery" => &["", "draft", "shipped", "delivered", "cancelled"],
            "return" => &["", "draft", "received", "cancelled"],
            _ => &["", "draft", "confirmed", "cancelled"],
        };
        let mut company_choices = vec![Choice::new("All", "")];
        company_choices.extend(
            state
                .companies
                .iter()
                .filter(|company| company.id > 0)
                .map(|company| Choice::new(&company.name, company.id.to_string())),
        );
        controls.push(ToolbarControl::select(
            "commerce-company",
            "company",
            "Company",
            state.list.filters.get("company").map_or("", String::as_str),
            company_choices,
        ));
        controls.push(ToolbarControl::select(
            "commerce-status",
            "status",
            "Status",
            state.list.filters.get("status").map_or("", String::as_str),
            statuses
                .iter()
                .map(|s| Choice::new(if s.is_empty() { "All" } else { *s }, *s))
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
    let confirmation = if let Some((_, key, input)) = &state.pending {
        let detail = if key == crate::invoice::OPERATION {
            crate::invoice::NOTE.to_owned()
        } else {
            format!(
                "Set status to {}. {}",
                text(input, "status"),
                match text(input, "status") {
                    "confirmed" => "Finance can use this confirmed order to prepare an invoice.",
                    "received" => "Receiving this return publishes the return event for stock and credit notes.",
                    _ => "The change stays in the status history.",
                }
            )
        };
        render(&ConfirmDialog {
            id: "commerce-confirm",
            consequence: "Change this record?",
            detail: &detail,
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
        kind: state.kind,
        delivery_link: state
            .record
            .as_ref()
            .filter(|r| r.kind == "order" && r.status == "confirmed")
            .map(|r| format!("/commerce/delivery-orders?order_number={}", r.code))
            .unwrap_or_default(),
        return_link,
        invoice_notice: state.invoice_notice.clone(),
        invoice_href: state
            .invoice_document_id
            .map(|id| format!("/finance/receivables/invoices/{id}"))
            .unwrap_or_default(),
        source_loaded: state.source.is_some(),
        record_id: state.id.map(|id| id.to_string()).unwrap_or_default(),
        back: path_for_kind(state.kind),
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
        line_errors: state
            .line_errors
            .iter()
            .filter(|(key, _)| !super::documents_pickers::shows_beside_field(key))
            .flat_map(|(_, messages)| messages.clone())
            .collect(),
        flash,
        fields: create_fields(state),
        customer_picker: state.customer_picker.clone(),
        currency: {
            let mut currency = Combobox::new("form-currency_code", "form[currency_code]")
                .label(if state.kind == "quotation" {
                    "Currency *"
                } else {
                    "Currency"
                })
                .options(state.currency_choices.clone())
                .value(state.form.get("currency_code").cloned().unwrap_or_default())
                .errors(
                    state
                        .errors
                        .get("currency_code")
                        .cloned()
                        .unwrap_or_default(),
                );
            if state.kind == "quotation" {
                currency = currency.attrs(Attrs {
                    required: true,
                    ..Attrs::default()
                });
            }
            currency
        },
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
        invoice_action: state.manage
            && state.invoice_allowed
            && !state.invoice_draft
            && matches!(state.kind, "quotation" | "order")
            && state.record.is_some(),
        confirmation,
        header_panels,
        bottom_panels,
        errors: state
            .errors
            .iter()
            .filter(|(key, _)| !super::documents_pickers::shows_beside_field(key))
            .flat_map(|(_, messages)| messages.clone())
            .collect(),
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
    kind: &'a str,
    record_id: String,
    delivery_link: String,
    return_link: String,
    invoice_notice: String,
    invoice_href: String,
    source_loaded: bool,
    back: &'a str,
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
    customer_picker: Html,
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
    invoice_action: bool,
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
