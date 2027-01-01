//! Rendering for quotations, sales orders, delivery orders and sales returns.
use super::{
    documents::DocState,
    documents_email::{
        render_email_modal, render_email_status, status_filter_options, transition_confirmation,
    },
    documents_facts::{
        create_fields, displayed_tax_code, format_date, line_fields, render_detail_facts,
        render_shipping_facts, shipping_create_fields,
    },
    documents_pickers::PRICES_INCLUDE_TAX,
    format_money_with_currency, format_price_with_currency, format_quantity, header_action_slot,
    path_for_kind, render, title_case, title_for_kind,
};
use crate::{prepare::text, MODULE};
use askama::Template;
use bilibi_database::Result;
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

fn list_filters_hide_rows(state: &DocState) -> bool {
    !state.list.search.trim().is_empty()
        || state
            .list
            .filters
            .get("status")
            .is_some_and(|status| !status.is_empty())
}

fn empty_list_copy(kind: &str, filtered: bool) -> (&'static str, &'static str) {
    let (none_yet, add, matched) = match kind {
        "quotation" => (
            "No quotations yet",
            "Add a quotation.",
            "No quotations match these filters.",
        ),
        "delivery" => (
            "No delivery orders yet",
            "Add a delivery order.",
            "No delivery orders match these filters.",
        ),
        "return" => (
            "No sales returns yet",
            "Add a sales return.",
            "No sales returns match these filters.",
        ),
        _ => (
            "No sales orders yet",
            "Add a sales order.",
            "No sales orders match these filters.",
        ),
    };
    if filtered {
        (matched, "")
    } else {
        (none_yet, add)
    }
}

fn external_notice(state: &DocState) -> String {
    let Some(record) = state.record.as_ref() else {
        return String::new();
    };
    let notice = crate::external::notice(record);
    let Some(on) = record.external_on.as_deref().filter(|on| !on.is_empty()) else {
        return notice;
    };
    notice.replacen(
        &format!(" on {on}."),
        &format!(" on {}.", format_date(state, on)),
        1,
    )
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
    let mut lines_card_actions = Html::EMPTY;
    let mut detail = Html::EMPTY;
    let mut shipping_html = Html::EMPTY;
    let mut shipping_detail_open = false;
    let mut custom_html = Html::EMPTY;
    let mut history = Html::EMPTY;
    let mut delivery_link = String::new();
    let mut return_link = String::new();

    if let Some(record) = &state.record {
        detail = render_detail_facts(state, record)?;
        shipping_html = render_shipping_facts(state, record)?;
        shipping_detail_open = crate::shipping::TEXT_FIELDS
            .iter()
            .any(|(k, ..)| !text(&record.shipping, k).is_empty())
            || record.shipping["container_count"].as_i64().is_some()
            || !text(&record.shipping, "etd").is_empty()
            || !text(&record.shipping, "eta").is_empty()
            || [
                "ship_container_type",
                "ship_container_count",
                "ship_vessel_voyage",
                "ship_seal_number",
                "ship_port_of_loading",
                "ship_port_of_discharge",
                "ship_etd",
                "ship_eta",
            ]
            .iter()
            .any(|k| state.statuses.get(k).lasting());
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
        if record.kind == "order" && record.status == "confirmed" {
            let has_available = record.facts["lines"].as_array().is_some_and(|lines| {
                lines.iter().any(|l| {
                    Decimal::from_str(text(l, "available")).is_ok_and(|q| q > Decimal::ZERO)
                })
            });
            if has_available {
                delivery_link = format!(
                    "/commerce/delivery-orders?company={}&order_number={}",
                    record.company_id, record.code
                );
            }
            let has_returnable = record.facts["lines"].as_array().is_some_and(|lines| {
                lines.iter().any(|l| {
                    Decimal::from_str(text(l, "returnable")).is_ok_and(|q| q > Decimal::ZERO)
                })
            });
            if has_returnable && state.can_return {
                return_link = format!(
                    "/commerce/sales-returns?company={}&order_number={}",
                    record.company_id, record.code
                );
            }
        }
        if crate::external::is_marked(record) {
            delivery_link.clear();
            return_link.clear();
        }

        if let Some(lines) = record.facts["lines"].as_array() {
            if state.can_edit_draft_lines(record) {
                let tc = state.tax_codes.as_deref();
                body = super::documents_grid::render_lines_worksheet(
                    record,
                    state.grid_lines(record).unwrap_or(lines),
                    state.line_tax.grid_default.as_ref(),
                    state.places,
                )?;
                lines_card_actions = super::documents_grid::render_tax_codes_strip(tc)?;
            } else {
                body = super::documents_grid::render_lines_table(state, record, lines)?;
            }
        }
        history = super::documents_history::render_history(state)?;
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
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| text(&r.facts, "customer_name"));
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
                            body: super::customer_cell(customer_name, customer_code)?,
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
                            body: Html::text(&format!("#{}", r.code)),
                        })?,
                    );
                if let Some(date) = state.order_dates.get(&r.id) {
                    row = row.slot("order_date", Html::text(&format_date(state, date)));
                }
                if state.kind == "order" && r.status == "confirmed" && r.undone_return_id.is_none()
                {
                    let delivery =
                        super::documents_facts::order_delivery_summary(r).unwrap_or_default();
                    row = row.slot("delivery", Html::text(delivery));
                }
                let packing = super::documents_facts::format_packing_label(&r.facts);
                let currency = text(&r.facts, "currency_code");
                let subtotal = format_money_with_currency(text(&r.facts, "subtotal"), currency);
                let tax_total = format_money_with_currency(text(&r.facts, "tax_total"), currency);
                let status_label = if r.undone_return_id.is_some() {
                    "Undone".to_owned()
                } else {
                    title_case(&r.status)
                };
                let order_num = {
                    let raw = text(&r.facts, "order_number");
                    if raw.is_empty() {
                        String::new()
                    } else {
                        format!("#{raw}")
                    }
                };
                for (key, value) in [
                    ("order", order_num.as_str()),
                    ("packing_number", packing.as_str()),
                    ("currency_code", currency),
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
                    Html::text(&format_money_with_currency(
                        text(&r.facts, "total"),
                        currency,
                    )),
                );
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut table = state.columns.flex_table("commerce-table", rows);
        if state.kind == "order" {
            // The default phone card stops after company and number, hiding the total and fulfilment.
            table = table.phone_columns(&[
                "customer",
                "code",
                "total",
                "status",
                "delivery",
                "order_date",
                "company",
            ]);
            if let Some(total) = table.columns.iter_mut().find(|column| column.id == "total") {
                total.align_right = true;
            }
            // The shared phone card shows four declared key fields plus a column marked
            // as an extra field, keeping Company beside Total, Delivery and Order date.
            if let Some(company) = table
                .columns
                .iter_mut()
                .find(|column| column.id == "company")
            {
                company.added = true;
            }
        }
        table.event = "grid";
        table.caption = title_for_kind(state.kind);
        table.framed = false;
        if state.rows.is_empty() {
            let (title, detail) = empty_list_copy(state.kind, list_filters_hide_rows(state));
            table.empty = Some(TableEmpty::State(EmptyState::missing(title, detail)));
        }
        body = render(&table)?;
    }

    let search_placeholder = match state.kind {
        "delivery" => "Search number, customer, sales order, or packing no…",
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
        let statuses = status_filter_options(state.kind);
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

    let status_event = match state.kind {
        "quotation" => "quotation_transition",
        "delivery" => "delivery_transition",
        "return" => "return_transition",
        _ => "order_transition",
    };
    let mut reason_action = "";
    let mut reason_status = "cancelled";
    let action_fields = vec![Field::in_form("form", "reason").label("Reason").required()];
    let confirmation = if let Some((_, _key, input)) = &state.pending {
        let (consequence, detail, confirm) = transition_confirmation(state.kind, input);
        render(&ConfirmDialog {
            id: "commerce-confirm",
            consequence,
            detail: &detail,
            confirm,
            working: "Saving…",
            confirm_event: "confirm_action",
            cancel_event: "close",
        })?
    } else {
        super::counter_view::undo_confirmation(state)?
    };
    // The counter sale action is only offered where it can run: the person may
    // manage and confirm orders for the selected company, and the form is not
    // copying a quotation (which supplies its own customer and lines).
    let counter_sale = state.can_post_counter_sale
        && state
            .form
            .get("quotation_number")
            .is_none_or(|number| number.trim().is_empty());

    let shipping_fields = shipping_create_fields(state);
    let shipping_open = state.errors.keys().any(|k| {
        const SHIP_KEYS: &[&str] = &[
            "container_type",
            "container_count",
            "vessel_voyage",
            "seal_number",
            "port_of_loading",
            "port_of_discharge",
            "etd",
            "eta",
            "shipping",
        ];
        SHIP_KEYS.contains(&k.as_str())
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
                .filter(|s| !s.is_empty())
                .cloned()
                .unwrap_or_else(|| text(&record.facts, "customer_name").to_owned());
            let currency = text(&record.facts, "currency_code");
            let lines = record.facts["lines"]
                .as_array()
                .map(|arr| {
                    arr.iter()
                        .map(|l| PreviewLine {
                            description: text(l, "description").to_owned(),
                            qty: format_quantity(text(l, "quantity")),
                            unit: text(l, "unit").to_owned(),
                            unit_price: format_price_with_currency(
                                text(l, "unit_price"),
                                state.places,
                                currency,
                            ),
                            tax: format_money_with_currency(text(l, "tax_total"), currency),
                            total: format_money_with_currency(text(l, "total"), currency),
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
                currency: String::new(),
                lines,
                subtotal: format_money_with_currency(text(&record.facts, "subtotal"), currency),
                tax_total: format_money_with_currency(text(&record.facts, "tax_total"), currency),
                grand_total: format_money_with_currency(text(&record.facts, "total"), currency),
                close_event: "close_preview".into(),
            })?;
        } else {
            if state.kind == "quotation" && record.status == "accepted" {
                if let Some((id, number)) = &state.related {
                    header_actions.push(&render(&Button {
                        id: "commerce-open-order",
                        href: &format!("/commerce/sales-orders/{id}"),
                        variant: ButtonVariant::Primary,
                        body: Html::text(&format!("Sales order #{number}")),
                        ..Button::default()
                    })?);
                } else if state.manage {
                    header_actions.push(&render(&Button {
                        id: "commerce-create-order",
                        event: "order_from_quotation",
                        working: "Creating…",
                        variant: ButtonVariant::Primary,
                        body: Html::text("Create sales order"),
                        ..Button::default()
                    })?);
                }
            }
            if state.manage && !crate::external::is_marked(record) {
                let mut next = |status: &'static str, label: &str, primary: bool| -> Result<()> {
                    header_actions.push(&render(&Button {
                        id: &format!("commerce-{status}"),
                        event: status_event,
                        data_key: status,
                        working: "Saving…",
                        variant: if primary {
                            ButtonVariant::Primary
                        } else {
                            ButtonVariant::Secondary
                        },
                        body: Html::text(label),
                        ..Button::default()
                    })?);
                    Ok(())
                };
                match (state.kind, record.status.as_str()) {
                    ("quotation", "draft" | "sent") => {
                        let draft = record.status == "draft";
                        if text(&record.facts, "valid_until") >= state.today.as_str() {
                            next("accepted", "Mark accepted", !draft)?;
                            if draft {
                                next("sent", "Mark as sent", false)?;
                            }
                            reason_status = "rejected";
                            reason_action = "Reject quotation";
                            header_actions.push(&render(&Button {
                                id: "commerce-send-email",
                                event: "open_send_email",
                                variant: if draft {
                                    ButtonVariant::Primary
                                } else {
                                    ButtonVariant::Secondary
                                },
                                body: Html::text("Send email"),
                                ..Button::default()
                            })?);
                        } else if !draft {
                            next("expired", "Mark expired", true)?;
                        }
                    }
                    ("order", "draft") => {
                        if state.confirm {
                            next("confirmed", "Confirm order", true)?;
                        }
                        reason_action = "Cancel order";
                    }
                    ("order", "confirmed")
                        if super::documents_facts::order_delivery_summary(record)
                            == Some("Not shipped") =>
                    {
                        reason_action = "Cancel order"
                    }
                    ("delivery", "draft" | "shipped") => {
                        next("delivered", "Mark delivered", true)?;
                        if record.status == "draft" {
                            next("shipped", "Mark shipped", false)?;
                        }
                        reason_action = "Cancel delivery";
                    }
                    ("return", "draft") => {
                        next("received", "Mark received", true)?;
                        reason_action = "Cancel return";
                    }
                    _ => {}
                }
            }
            if state.kind == "quotation" && state.manage {
                header_actions.push(&render(&Button {
                    id: "commerce-duplicate",
                    button_type: "button",
                    event: "duplicate_quotation",
                    working: "Duplicating…",
                    body: Html::text("Duplicate"),
                    ..Button::default()
                })?);
            }
            header_actions.push(&super::documents_facts::render_pdf_header_action(
                state, record,
            )?);
            header_actions.push(&super::documents_facts::render_invoice_header_action(
                state, record,
            )?);
            if state.manage && !delivery_link.is_empty() {
                header_actions.push(&render(&Button {
                    id: "order-delivery",
                    href: &delivery_link,
                    body: Html::text("+ Delivery order"),
                    ..Button::default()
                })?);
            }
            if !return_link.is_empty() {
                header_actions.push(&render(&Button {
                    id: "order-return",
                    href: &return_link,
                    body: Html::text("+ Sales return"),
                    ..Button::default()
                })?);
            }
            if state.kind == "order" && state.manage {
                header_actions.push(&render(&Button {
                    id: "commerce-copy-to-quotation",
                    button_type: "button",
                    event: "copy_order_to_quotation",
                    working: "Creating…",
                    body: Html::text("Copy to quotation"),
                    ..Button::default()
                })?);
            }
            header_actions.push(&render(&Button {
                id: "commerce-preview",
                event: "open_preview",
                body: Html::text("Preview"),
                ..Button::default()
            })?);
            header_actions.push(&state.undo_action);
        }
        header_actions.push(&render(&BackLink {
            id: "commerce-back",
            href: path_for_kind(state.kind),
            title: back_title,
            ..BackLink::default()
        })?);
    } else if state.manage && !state.counter.is_active(state.kind, state.id) {
        let noun = match state.kind {
            "quotation" => "Quotation",
            "delivery" => "Delivery order",
            "return" => "Sales return",
            _ => "Sales order",
        };
        header_actions.push(&render(&CreateButton {
            id: "commerce-new",
            noun,
            event: "new",
            button_type: "button",
            ..CreateButton::default()
        })?);
    }

    let email_status_html = render_email_status(state)?;
    let email_modal = match &state.record {
        Some(record) => render_email_modal(state, record)?,
        None => Html::EMPTY,
    };
    let lot_modal = match &state.record {
        Some(record) => super::documents_lot_modal::render_lot_modal(state, record)?,
        None => Html::EMPTY,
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
        status_event,
        heading: state.heading(),
        header_actions,
        previewing: state.previewing,
        preview_html,
        kind: state.kind,
        counter_sale,
        on_account: state.can_sell_on_account,
        external_notice: external_notice(state),
        invoice_notice: state.invoice_notice.clone(),
        invoice_pending: state.invoice_receiver_mounted
            && state.invoice_draft
            && state.invoice_document_id.is_none(),
        can_save_source: state.source.is_some(),
        record_id: state.id.map(|id| id.to_string()).unwrap_or_default(),
        is_detail: state.id.is_some(),
        editing: state.editing,
        flash,
        fields: create_fields(state),
        customer_picker: state.customer_picker.clone(),
        contact_picker: state.contact_picker.clone(),
        currency: {
            let mut currency = Combobox::new("form-currency_code", "form[currency_code]")
                .label("Currency")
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
        margins: &state.margins,
        lines: line_fields(state),
        line_price_baselines: state.line_price_baselines(),
        lines_card_id: state.lines_card_id(),
        order_prices_include_tax_baseline: if state.kind == "order" && !state.copies_quotation() {
            state
                .form
                .get(PRICES_INCLUDE_TAX)
                .map(|value| if value == "true" { "true" } else { "false" })
        } else {
            None
        },
        line_tax_baselines: if matches!(state.kind, "quotation" | "order") {
            (0..state.line_count)
                .map(|i| {
                    (
                        displayed_tax_code(state, &format!("line_{i}_tax_code")),
                        state
                            .form
                            .get(&format!("line_{i}_tax_rate"))
                            .map_or("", String::as_str),
                    )
                })
                .collect()
        } else {
            Vec::new()
        },
        source_lines: state.source_line_controls.clone(),
        pickers: state.pickers.clone(),
        line_description: match state.kind {
            "delivery" | "return" => "",
            _ => "Choose a product to fill in its details and price, or type a description.",
        },
        line_count: state.line_count,
        tabs: super::counter_view::render_order_tabs(state)?,
        counter_active: state.counter.is_active(state.kind, state.id),
        counter_html: if state.counter.is_active(state.kind, state.id) {
            super::counter_view::render_counter_tab(state)?
        } else {
            Html::EMPTY
        },
        body,
        lines_card_actions,
        detail,
        shipping_html,
        shipping_detail_open,
        custom_html,
        history,
        toolbar,
        pagination,
        action_fields,
        reason_action,
        reason_status,
        confirmation,
        email_status_html,
        email_modal,
        lot_modal,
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
    margins: &'a super::documents_margin::Margins,
    variant: PageVariant,
    create_title: &'a str,
    create_event: &'a str,
    status_event: &'a str,
    heading: String,
    header_actions: Html,
    previewing: bool,
    preview_html: Html,
    kind: &'a str,
    counter_sale: bool,
    on_account: bool,
    record_id: String,
    external_notice: String,
    invoice_notice: String,
    invoice_pending: bool,
    can_save_source: bool,
    is_detail: bool,
    editing: bool,
    flash: FlashMap<'a>,
    fields: Vec<Field>,
    customer_picker: Html,
    contact_picker: Html,
    currency: Combobox,
    incoterm: Combobox,
    payment_term: Combobox,
    shipping_fields: Vec<Field>,
    shipping_open: bool,
    custom_controls: Vec<Html>,
    lines: Vec<Vec<Field>>,
    line_price_baselines: Vec<&'a str>,
    lines_card_id: String,
    order_prices_include_tax_baseline: Option<&'a str>,
    line_tax_baselines: Vec<(&'a str, &'a str)>,
    source_lines: Vec<Html>,
    pickers: Vec<Html>,
    line_count: usize,
    line_description: &'a str,
    tabs: Html,
    counter_active: bool,
    counter_html: Html,
    body: Html,
    lines_card_actions: Html,
    detail: Html,
    shipping_html: Html,
    shipping_detail_open: bool,
    custom_html: Html,
    history: Html,
    toolbar: Html,
    pagination: Html,
    action_fields: Vec<Field>,
    reason_action: &'a str,
    reason_status: &'a str,
    confirmation: Html,
    email_status_html: Html,
    email_modal: Html,
    lot_modal: Html,
    header_panels: Html,
    bottom_panels: Html,
    errors: Vec<String>,
}

#[derive(Template)]
#[template(path = "cluster.html")]
struct Cluster {
    parts: Vec<Html>,
}
