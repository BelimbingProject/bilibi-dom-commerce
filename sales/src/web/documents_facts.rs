//! Create-form fields and detail/shipping fact rendering for commerce documents.
use super::{documents::DocState, format_money, render, title_case};
use crate::{prepare::text, shipping, Record};
use bilibi_database::Result;
use bilibi_ui::*;
use rust_decimal::Decimal;
use std::{collections::HashMap, str::FromStr};

fn tax_code_choices(codes: &[bilibi_ports::TaxCode], current: &str) -> Vec<Choice> {
    let mut options = Vec::with_capacity(codes.len() + 2);
    if !codes.iter().any(|tc| tc.code.eq_ignore_ascii_case("NONE")) {
        options.push(Choice::new("NONE (0%)", "NONE"));
    }
    for tc in codes {
        let rate = tc.rate.normalize();
        let pct = format!("{rate}%");
        let label = if tc.name.contains(&pct) {
            format!("{} — {}", tc.code, tc.name)
        } else {
            format!("{} — {} ({pct})", tc.code, tc.name)
        };
        options.push(Choice::new(label, &tc.code));
    }
    let trimmed = current.trim();
    if !trimmed.is_empty()
        && !trimmed.eq_ignore_ascii_case("NONE")
        && !codes.iter().any(|tc| tc.code.eq_ignore_ascii_case(trimmed))
    {
        options.push(Choice::new(format!("{trimmed} (inactive)"), trimmed));
    }
    options
}

pub(super) fn sync_tax_rate_for_code(
    codes: &[bilibi_ports::TaxCode],
    prev_code: Option<&str>,
    new_code: Option<&str>,
    form: &mut HashMap<String, String>,
    rate_key: &str,
) {
    let prev = prev_code.map(str::trim).unwrap_or("");
    let next = new_code.map(str::trim).unwrap_or("");
    if prev.eq_ignore_ascii_case(next) {
        return;
    }
    if let Some(tc) = codes.iter().find(|tc| tc.code.eq_ignore_ascii_case(next)) {
        form.insert(rate_key.into(), tc.rate.normalize().to_string());
    } else if next.is_empty() || next.eq_ignore_ascii_case("NONE") {
        form.insert(rate_key.into(), "0".into());
    }
}

pub(super) fn form_field(state: &DocState, key: &str, label: &str) -> Field {
    Field::in_form("form", key)
        .label(label)
        .value(state.form.get(key).cloned().unwrap_or_default())
        .errors(state.errors.get(key).cloned().unwrap_or_default())
}

fn company_field(state: &DocState) -> Field {
    form_field(state, "company_id", "Company")
        .kind(InputKind::Select)
        .options(
            state
                .companies
                .iter()
                .filter(|company| company.id > 0)
                .map(|company| Choice::new(&company.name, company.id.to_string()))
                .collect(),
        )
}

pub(super) fn create_fields(state: &DocState) -> Vec<Field> {
    if state.kind == "delivery" {
        return vec![
            company_field(state),
            form_field(state, "order_number", "Sales order number")
                .required()
                .hint("Load the lines to choose full or partial quantities."),
            form_field(state, "reference", "Reference"),
            form_field(state, "ship_to", "Ship-to address")
                .kind(InputKind::Textarea)
                .hint("Printed on the delivery order."),
        ];
    }
    if state.kind == "return" {
        return vec![
            company_field(state),
            form_field(state, "order_number", "Sales order number")
                .required()
                .hint("Load delivered lines to choose return quantities."),
            form_field(state, "reference", "Reference"),
            form_field(state, "reason", "Return reason"),
        ];
    }
    let mut fields = vec![
        company_field(state),
        form_field(state, "price_on", "Pricing date")
            .kind(InputKind::Date)
            .hint("Uses selling prices active on this date."),
        form_field(state, "reference", "Reference"),
    ];
    if state.kind == "quotation" {
        fields.push(
            form_field(state, "valid_until", "Valid until")
                .required()
                .kind(InputKind::Date),
        );
    }
    if state.kind == "order" {
        fields.push(
            form_field(state, "quotation_number", "Accepted quotation number")
                .hint("Leave blank to enter the order yourself."),
        );
    }
    fields
}

pub(super) fn shipping_create_fields(state: &DocState) -> Vec<Field> {
    if state.kind != "order" {
        return Vec::new();
    }
    let mut fields: Vec<Field> = shipping::TEXT_FIELDS
        .iter()
        .map(|(k, label, _)| form_field(state, &format!("ship_{k}"), label))
        .collect();
    fields.insert(
        1,
        form_field(state, "ship_container_count", "Container count"),
    );
    fields.push(form_field(state, "ship_etd", "Estimated departure (ETD)").kind(InputKind::Date));
    fields.push(form_field(state, "ship_eta", "Estimated arrival (ETA)").kind(InputKind::Date));
    fields
}

pub(super) fn line_fields(state: &DocState) -> Vec<Vec<Field>> {
    if matches!(state.kind, "delivery" | "return") {
        let Some(lines) = state
            .source
            .as_ref()
            .and_then(|r| r.facts["lines"].as_array())
        else {
            return Vec::new();
        };
        return lines
            .iter()
            .enumerate()
            .filter_map(|(i, line)| {
                let qty_key = if state.kind == "delivery" {
                    "available"
                } else {
                    "returnable"
                };
                if state.kind == "return"
                    && Decimal::from_str(text(line, qty_key)).is_ok_and(|q| q <= Decimal::ZERO)
                {
                    return None;
                }
                let label = format!("{} ({})", text(line, "description"), text(line, "unit"));
                let hint = if state.kind == "delivery" {
                    format!(
                        "Ordered {}, shipped {}, delivered {}, remaining {}, available {} (blank or 0 skips).",
                        text(line, "quantity"),
                        text(line, "shipped"),
                        text(line, "delivered"),
                        text(line, "remaining"),
                        text(line, "available")
                    )
                } else {
                    format!(
                        "Ordered {}, delivered {}, returned {}, returnable {} (blank or 0 skips).",
                        text(line, "quantity"),
                        text(line, "delivered"),
                        text(line, "returned"),
                        text(line, "returnable")
                    )
                };
                Some(vec![form_field(
                    state,
                    &format!("line_{i}_quantity"),
                    &label,
                )
                .hint(hint)])
            })
            .collect();
    }
    (0..state.line_count)
        .map(|i| {
            let mut fields = Vec::new();
            let has_product = state.form.contains_key(&format!("line_{i}_product"));
            for (k, l) in [
                ("description", "Description"),
                ("quantity", "Quantity"),
                ("unit", "Unit"),
                ("unit_price", "Unit price"),
                ("tax_code", "Tax code"),
                ("tax_rate", "Tax rate (%)"),
            ] {
                let mut field = form_field(state, &format!("line_{i}_{k}"), l);
                if k == "tax_code" {
                    if let Some(codes) = &state.tax_codes {
                        let current = state
                            .form
                            .get(&format!("line_{i}_tax_code"))
                            .map(String::as_str)
                            .unwrap_or("");
                        field = field
                            .kind(InputKind::Select)
                            .value(if current.is_empty() { "NONE" } else { current })
                            .options(tax_code_choices(codes, current));
                    }
                } else if k == "tax_rate" && state.tax_codes.is_some() {
                    field = field.hint("Leave blank to use the tax code rate.");
                }
                fields.push(if has_product && ["description", "unit"].contains(&k) {
                    field.readonly()
                } else {
                    field
                });
            }
            fields
        })
        .collect()
}

pub(super) fn draft_line_fields(state: &DocState) -> Vec<Field> {
    if state.editing_line.is_none() {
        return Vec::new();
    }
    let has_product = state.line_form.contains_key("product");
    [
        ("description", "Description"),
        ("quantity", "Quantity"),
        ("unit", "Unit"),
        ("unit_price", "Unit price"),
        ("tax_code", "Tax code"),
        ("tax_rate", "Tax rate (%)"),
    ]
    .into_iter()
    .map(|(k, label)| {
        let mut f = Field::in_form("line", k)
            .label(label)
            .value(state.line_form.get(k).cloned().unwrap_or_default())
            .errors(state.line_errors.get(k).cloned().unwrap_or_default());
        if k == "tax_code" {
            if let Some(codes) = &state.tax_codes {
                let current = state.line_form.get(k).map(String::as_str).unwrap_or("");
                f = f
                    .kind(InputKind::Select)
                    .value(if current.is_empty() { "NONE" } else { current })
                    .options(tax_code_choices(codes, current));
            }
        } else if k == "tax_rate" && state.tax_codes.is_some() {
            f = f.hint("Leave blank to use the tax code rate.");
        }
        if has_product && ["description", "unit"].contains(&k) {
            f = f.readonly();
        }
        f
    })
    .collect()
}

pub(super) fn format_date(state: &DocState, raw: &str) -> String {
    raw.parse::<jiff::civil::Date>()
        .map(|d| state.display.render_date(d))
        .unwrap_or_else(|_| {
            if raw.is_empty() {
                "—".into()
            } else {
                raw.to_owned()
            }
        })
}

fn render_inline_fact(
    state: &DocState,
    record: &Record,
    key: &str,
    label: &str,
    editable: bool,
    is_date: bool,
    allow_empty: bool,
) -> Result<Html> {
    let raw = text(&record.facts, key).to_owned();
    let save_event = if state.kind == "quotation" {
        "save_quotation_field"
    } else {
        "save_order_field"
    };
    let mut field = InlineField::new(
        format!("doc-{}", key.replace('_', "-")),
        key,
        format!("Edit {label}"),
        raw.clone(),
    )
    .version(record.revision)
    .status(state.statuses.get(key));
    field.id_value = record.id.to_string();
    field.save_event = save_event.into();
    field.editable = editable;
    if allow_empty {
        field = field.allow_empty();
    }
    if is_date {
        field = field.input_type("date");
        if let Ok(d) = raw.parse::<jiff::civil::Date>() {
            field = field.display_value(state.display.render_date(d));
        }
    }
    render(&InlineEdit { field })
}

pub(super) fn format_packing_label(facts: &serde_json::Value) -> String {
    let num = text(facts, "packing_number");
    if !num.is_empty() {
        if num.starts_with("PKG-") {
            num.to_owned()
        } else {
            format!("PKG-{num}")
        }
    } else if let Some(id) = facts["packing_list_id"].as_i64().filter(|id| *id > 0) {
        format!("PKG-{id}")
    } else {
        String::new()
    }
}

fn order_delivery_summary(record: &Record) -> Option<&'static str> {
    let lines = record.facts["lines"].as_array().filter(|l| !l.is_empty())?;
    let mut all_delivered = true;
    let mut all_dispatched = true;
    let mut any_delivered = false;
    let mut any_shipped = false;
    let mut any_reserved = false;
    for line in lines {
        let ordered = Decimal::from_str(text(line, "quantity")).unwrap_or(Decimal::ZERO);
        let shipped = Decimal::from_str(text(line, "shipped")).unwrap_or(Decimal::ZERO);
        let delivered = Decimal::from_str(text(line, "delivered")).unwrap_or(Decimal::ZERO);
        let available = Decimal::from_str(text(line, "available")).unwrap_or(ordered);
        if delivered < ordered {
            all_delivered = false;
        }
        if shipped + delivered < ordered {
            all_dispatched = false;
        }
        if delivered > Decimal::ZERO {
            any_delivered = true;
        }
        if shipped > Decimal::ZERO {
            any_shipped = true;
        }
        if available < ordered {
            any_reserved = true;
        }
    }
    Some(if all_delivered {
        "All delivered"
    } else if all_dispatched {
        "All shipped"
    } else if any_delivered {
        "Partially delivered"
    } else if any_shipped {
        "Partially shipped"
    } else if any_reserved {
        "Delivery drafted"
    } else {
        "Not shipped"
    })
}

pub(super) fn render_detail_facts(state: &DocState, record: &Record) -> Result<Html> {
    let editable_draft = state.manage
        && record.status == "draft"
        && matches!(state.kind, "quotation" | "order")
        && !crate::external::is_marked(record);
    let save_event = if state.kind == "quotation" {
        "save_quotation_field"
    } else {
        "save_order_field"
    };

    if matches!(state.kind, "delivery" | "return") {
        let mut facts = vec![
            Fact {
                title: "Status",
                id: "status",
                value: Html::text(&title_case(&record.status)),
            },
            Fact {
                title: "Number",
                id: "code",
                value: Html::text(&format!("#{}", record.code)),
            },
            Fact {
                title: "Customer",
                id: "customer",
                value: state.customer_display.clone(),
            },
            Fact {
                title: "Sales order number",
                id: "order_number",
                value: Html::text(&{
                    let raw = text(&record.facts, "order_number");
                    if raw.is_empty() {
                        String::new()
                    } else {
                        format!("#{raw}")
                    }
                }),
            },
            Fact {
                title: "Reference",
                id: "reference",
                value: Html::text(text(&record.facts, "reference")),
            },
        ];
        if state.kind == "delivery" {
            let packing = format_packing_label(&record.facts);
            if !packing.is_empty() {
                facts.push(Fact {
                    title: "Packing list",
                    id: "packing_list",
                    value: Html::text(&packing),
                });
            }
        }
        if state.kind == "return" {
            for (k, label) in [
                ("reason", "Reason"),
                ("currency_code", "Currency"),
                ("subtotal", "Subtotal"),
                ("tax_total", "Tax"),
                ("total", "Total"),
            ] {
                let raw = text(&record.facts, k);
                let val = if matches!(k, "subtotal" | "tax_total" | "total") {
                    format_money(raw)
                } else {
                    raw.to_owned()
                };
                facts.push(Fact {
                    title: label,
                    id: k,
                    value: Html::text(&val),
                });
            }
        }
        return render(&Facts {
            id: "record-facts",
            items: facts,
        });
    }

    let curr_val = text(&record.facts, "currency_code").to_owned();
    let curr_field = {
        let mut f = InlineField::new(
            "doc-currency-code",
            "currency_code",
            "Edit currency",
            curr_val.clone(),
        )
        .version(record.revision)
        .status(state.statuses.get("currency_code"));
        f.id_value = record.id.to_string();
        f.save_event = save_event.into();
        f.editable = editable_draft;
        let editor = Combobox::new("doc-currency-code-input", "currency_code")
            .value(&curr_val)
            .options(state.currency_choices.clone())
            .wrapper_class("mb-0");
        render(&InlineChoice {
            field: f,
            display: Html::text(if curr_val.is_empty() {
                "—"
            } else {
                &curr_val
            }),
            editor: render(&editor)?,
        })?
    };

    let inco_val = text(&record.facts, "incoterm_code").to_owned();
    let inco_desc = text(&record.facts, "incoterm_description");
    let inco_display = if inco_val.is_empty() {
        "—".into()
    } else if inco_desc.is_empty() {
        inco_val.clone()
    } else {
        format!("{inco_val} — {inco_desc}")
    };
    let inco_field = {
        let mut f = InlineField::new(
            "doc-incoterm-code",
            "incoterm_code",
            "Edit Incoterm",
            inco_val.clone(),
        )
        .version(record.revision)
        .allow_empty()
        .status(state.statuses.get("incoterm_code"));
        f.id_value = record.id.to_string();
        f.save_event = save_event.into();
        f.editable = editable_draft;
        let mut opts = state.incoterm_choices.clone();
        if !inco_val.is_empty() && !opts.iter().any(|c| c.value == inco_val) {
            opts.push(Choice::new(&inco_display, &inco_val).detail(&inco_val));
        }
        let editor = Combobox::new("doc-incoterm-code-input", "incoterm_code")
            .value(&inco_val)
            .options(opts)
            .wrapper_class("mb-0");
        render(&InlineChoice {
            field: f,
            display: Html::text(&inco_display),
            editor: render(&editor)?,
        })?
    };

    let pay_val = text(&record.facts, "payment_term_code").to_owned();
    let pay_desc = text(&record.facts, "payment_term_description");
    let pay_display = if pay_val.is_empty() {
        "—".into()
    } else if pay_desc.is_empty() {
        pay_val.clone()
    } else {
        format!("{pay_val} — {pay_desc}")
    };
    let pay_field = {
        let mut f = InlineField::new(
            "doc-payment-term-code",
            "payment_term_code",
            "Edit payment term",
            pay_val.clone(),
        )
        .version(record.revision)
        .allow_empty()
        .status(state.statuses.get("payment_term_code"));
        f.id_value = record.id.to_string();
        f.save_event = save_event.into();
        f.editable = editable_draft;
        let mut opts = state.payment_term_choices.clone();
        if !pay_val.is_empty() && !opts.iter().any(|c| c.value == pay_val) {
            opts.push(Choice::new(&pay_display, &pay_val).detail(&pay_val));
        }
        let editor = Combobox::new("doc-payment-term-code-input", "payment_term_code")
            .value(&pay_val)
            .options(opts)
            .wrapper_class("mb-0");
        render(&InlineChoice {
            field: f,
            display: Html::text(&pay_display),
            editor: render(&editor)?,
        })?
    };

    let mut facts = vec![
        Fact {
            title: "Status",
            id: "status",
            value: Html::text(&title_case(&record.status)),
        },
        Fact {
            title: "Number",
            id: "code",
            value: Html::text(&format!("#{}", record.code)),
        },
        Fact {
            title: "Customer",
            id: "customer",
            value: state.customer_display.clone(),
        },
        Fact {
            title: "Currency",
            id: "currency_code",
            value: curr_field,
        },
        Fact {
            title: "Pricing date",
            id: "price_on",
            value: render_inline_fact(
                state,
                record,
                "price_on",
                "Pricing date",
                editable_draft,
                true,
                false,
            )?,
        },
        Fact {
            title: "Incoterm",
            id: "incoterm_code",
            value: inco_field,
        },
        Fact {
            title: "Payment term",
            id: "payment_term_code",
            value: pay_field,
        },
        Fact {
            title: "Reference",
            id: "reference",
            value: render_inline_fact(
                state,
                record,
                "reference",
                "Reference",
                editable_draft,
                false,
                true,
            )?,
        },
    ];
    if state.kind == "quotation" {
        facts.insert(
            3,
            Fact {
                title: "Contact",
                id: "contact",
                value: state.contact_detail_html.clone(),
            },
        );
        facts.push(Fact {
            title: "Valid until",
            id: "valid_until",
            value: render_inline_fact(
                state,
                record,
                "valid_until",
                "Valid until",
                editable_draft,
                true,
                false,
            )?,
        });
    }
    if state.kind == "order" && record.status == "confirmed" {
        if let Some(summary) = order_delivery_summary(record) {
            facts.insert(
                1,
                Fact {
                    title: "Delivery",
                    id: "delivery",
                    value: Html::text(summary),
                },
            );
        }
    }
    if !editable_draft {
        facts.push(Fact {
            title: "Subtotal",
            id: "subtotal",
            value: Html::text(&format_money(text(&record.facts, "subtotal"))),
        });
        facts.push(Fact {
            title: "Tax",
            id: "tax_total",
            value: Html::text(&format_money(text(&record.facts, "tax_total"))),
        });
        facts.push(Fact {
            title: "Total",
            id: "total",
            value: Html::text(&format_money(text(&record.facts, "total"))),
        });
    }
    render(&Facts {
        id: "record-facts",
        items: facts,
    })
}

pub(super) fn render_shipping_facts(state: &DocState, record: &Record) -> Result<Html> {
    if state.kind != "order" {
        return Ok(Html::EMPTY);
    }
    let editable = state.manage
        && matches!(record.status.as_str(), "draft" | "confirmed")
        && !state.fully_delivered
        && !crate::external::is_marked(record);
    let ship_inline =
        |key: &'static str, label: &'static str, is_date: bool| -> Result<Fact<'static>> {
            let raw = if key == "container_count" {
                record.shipping[key]
                    .as_i64()
                    .map(|n| n.to_string())
                    .unwrap_or_default()
            } else {
                text(&record.shipping, key).to_owned()
            };
            let mut f = InlineField::new(
                format!("ship-{}", key.replace('_', "-")),
                key,
                format!("Edit {label}"),
                raw.clone(),
            )
            .version(record.revision)
            .allow_empty()
            .status(state.statuses.get(&format!("ship_{key}")));
            f.id_value = record.id.to_string();
            f.save_event = "save_shipping_field".into();
            f.editable = editable;
            if is_date {
                f = f.input_type("date");
                if let Ok(d) = raw.parse::<jiff::civil::Date>() {
                    f = f.display_value(state.display.render_date(d));
                }
            }
            Ok(Fact {
                title: label,
                id: key,
                value: render(&InlineEdit { field: f })?,
            })
        };
    let items = vec![
        ship_inline("container_type", "Container type", false)?,
        ship_inline("container_count", "Container count", false)?,
        ship_inline("vessel_voyage", "Vessel / voyage", false)?,
        ship_inline("seal_number", "Seal number", false)?,
        ship_inline("port_of_loading", "Port of loading", false)?,
        ship_inline("port_of_discharge", "Port of discharge", false)?,
        ship_inline("etd", "ETD", true)?,
        ship_inline("eta", "ETA", true)?,
    ];
    render(&Facts {
        id: "shipping-facts",
        items,
    })
}

pub(super) fn render_invoice_header_action(state: &DocState, record: &Record) -> Result<Html> {
    if !state.invoice_receiver_mounted {
        return Ok(Html::EMPTY);
    }
    if let Some(invoice_id) = state.invoice_document_id {
        let href = format!("/finance/receivables/invoices/{invoice_id}");
        return render(&Button {
            id: "source-invoice",
            href: &href,
            body: Html::text("Open invoice"),
            ..Button::default()
        });
    }
    if state.manage
        && state.invoice_allowed
        && !state.invoice_draft
        && matches!(state.kind, "quotation" | "order")
        && !matches!(
            record.status.as_str(),
            "rejected" | "expired" | "cancelled" | "finished"
        )
        && !crate::external::is_marked(record)
    {
        return render(&Button {
            id: "create-invoice",
            button_type: "button",
            event: "create_invoice",
            working: "Creating…",
            body: Html::text("Create draft invoice"),
            ..Button::default()
        });
    }
    Ok(Html::EMPTY)
}

pub(super) fn render_pdf_header_action(state: &DocState, record: &Record) -> Result<Html> {
    match state.kind {
        "quotation" => {
            let href = format!("/commerce/quotations/{}/pdf", record.id);
            render(&Button {
                id: "quotation-print",
                href: &href,
                body: Html::text("Print / PDF"),
                ..Button::default()
            })
        }
        "delivery" => {
            let href = format!("/commerce/delivery-orders/{}/pdf", record.id);
            render(&Button {
                id: "delivery-print",
                href: &href,
                body: Html::text("Download PDF"),
                ..Button::default()
            })
        }
        _ => Ok(Html::EMPTY),
    }
}
