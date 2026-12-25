//! Structured `Lots for line N` modal editor on draft and shipped delivery
//! detail pages (`open_delivery_lots`, `close_delivery_lots`, `save_delivery_lot`).
use super::{
    contract_error_message,
    documents::DocState,
    documents_lots::{
        build_lot_choices, decode_lot_choice, encode_lot_choice, extract_stored_line_lots,
        CreateLotSplitUi, MAX_UI_SPLITS,
    },
    format_quantity, render,
};
use crate::{contributions::PAGES, prepare::text, Record};
use askama::Template;
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Alert, Button, ButtonVariant, Combobox, Field, FlashMap, Form, Html, Modal, ModalWidth,
    StatusKind,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, str::FromStr};

#[derive(Default)]
pub(super) struct LotModalState {
    pub(super) open: bool,
    pub(super) line_number: i64,
    pub(super) description: String,
    pub(super) line_quantity: String,
    pub(super) unit: String,
    pub(super) product_id: i64,
    pub(super) rows: Vec<(String, String)>,
    pub(super) errors: Vec<String>,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% import "forms.html" as forms %}<div class="space-y-3"><input type="hidden" name="lot_edit[line_number]" value="{{ line_number }}" /><input type="hidden" name="lot_edit[count]" value="{{ rows.len() }}" />{% for split in rows.iter() %}<div class="grid gap-3 sm:grid-cols-2"><div>{% call forms::combobox(combo=split.lot_combobox) %}{% endcall %}</div><div class="flex items-start gap-2"><div class="min-w-0 flex-1">{% call forms::field_input(field=split.quantity_field) %}{% endcall %}</div>{% if split.removable %}<div class="pt-1">{% let rm_val = "remove_row:{}"|format(split.index) %}{% call ui::button(button_type="submit",name="intent",value=rm_val) %}Remove{% endcall %}</div>{% endif %}</div></div>{% endfor %}<div class="flex flex-wrap items-center gap-2">{% if can_add %}{% call ui::button(button_type="submit",name="intent",value="add_row") %}+ Split lot{% endcall %}{% endif %}{% if has_saved_lots %}{% call ui::button(button_type="submit",name="intent",value="clear_lots") %}Use oldest first{% endcall %}{% endif %}</div></div>"#,
    ext = "html"
)]
struct LotModalBodyTemplate<'a> {
    line_number: i64,
    rows: &'a [CreateLotSplitUi],
    can_add: bool,
    has_saved_lots: bool,
}

impl DocState {
    pub(super) async fn handle_lot_modal_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        v: &Value,
    ) -> Result<bool> {
        match event {
            "open_delivery_lots" => {
                if self.kind != "delivery" || !self.manage {
                    return Ok(true);
                }
                let Some(record) = self.record.as_ref().filter(|r| {
                    matches!(r.status.as_str(), "draft" | "shipped")
                        && !crate::external::is_marked(r)
                }) else {
                    return Ok(true);
                };
                let Ok(line_no) = text(v, "line").trim().parse::<i64>() else {
                    return Ok(true);
                };
                let Some(line) = record.facts["lines"].as_array().and_then(|arr| {
                    arr.iter()
                        .find(|l| l["line_number"].as_i64() == Some(line_no))
                }) else {
                    return Ok(true);
                };
                let mut rows = extract_stored_line_lots(line);
                let line_qty_norm = Decimal::from_str(text(line, "quantity"))
                    .map(|d| d.normalize().to_string())
                    .unwrap_or_else(|_| text(line, "quantity").trim().to_owned());
                if rows.len() == 1 && rows[0].1 == line_qty_norm {
                    rows[0].1.clear();
                }
                if rows.is_empty() {
                    rows.push((String::new(), String::new()));
                }
                self.lot_modal = LotModalState {
                    open: true,
                    line_number: line_no,
                    description: text(line, "description").to_owned(),
                    line_quantity: line_qty_norm,
                    unit: text(line, "unit").to_owned(),
                    product_id: line["product_id"].as_i64().unwrap_or(0),
                    rows,
                    errors: Vec::new(),
                };
                Ok(true)
            }
            "close_delivery_lots" => {
                self.lot_modal.open = false;
                self.lot_modal.errors.clear();
                Ok(true)
            }
            "save_delivery_lot" => {
                self.submit_lot_modal(db, scope, credential, v).await?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    async fn submit_lot_modal(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        if self.kind != "delivery" {
            return Ok(());
        }
        let Some(record) = self.record.clone() else {
            return Ok(());
        };
        let posted: HashMap<String, String> = v
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(k, val)| {
                let key = k.strip_prefix("lot_edit[")?.strip_suffix(']')?;
                Some((key.to_owned(), val.as_str()?.to_owned()))
            })
            .collect();
        let line_no = posted
            .get("line_number")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .unwrap_or(self.lot_modal.line_number);
        if line_no <= 0 {
            return Err(Error::Invalid);
        }
        let count = posted
            .get("count")
            .and_then(|s| s.trim().parse::<usize>().ok())
            .unwrap_or_else(|| self.lot_modal.rows.len().max(1))
            .clamp(1, MAX_UI_SPLITS);
        let mut parsed_rows = Vec::with_capacity(count);
        for r in 0..count {
            let code = posted
                .get(&format!("code_{r}"))
                .map(|s| decode_lot_choice(s))
                .unwrap_or_default();
            let qty = posted
                .get(&format!("qty_{r}"))
                .map(|s| s.trim().to_owned())
                .unwrap_or_default();
            parsed_rows.push((code, qty));
        }

        let intent = text(v, "intent");
        if intent == "add_row" {
            if parsed_rows.len() < MAX_UI_SPLITS {
                parsed_rows.push((String::new(), String::new()));
            }
            self.lot_modal.rows = parsed_rows;
            self.lot_modal.errors.clear();
            return Ok(());
        }
        if let Some(rm_s) = intent.strip_prefix("remove_row:") {
            if let Ok(rm_idx) = rm_s.trim().parse::<usize>() {
                if parsed_rows.len() > 1 && rm_idx < parsed_rows.len() {
                    parsed_rows.remove(rm_idx);
                }
            }
            self.lot_modal.rows = parsed_rows;
            self.lot_modal.errors.clear();
            return Ok(());
        }

        let patch = if intent == "clear_lots" {
            json!({
                "line_number": line_no,
                "lots": [],
            })
        } else {
            self.lot_modal.rows = parsed_rows.clone();
            let active: Vec<(String, String)> = parsed_rows
                .into_iter()
                .filter(|(c, q)| !c.is_empty() || !q.is_empty())
                .collect();
            if active.is_empty() {
                json!({
                    "line_number": line_no,
                    "lots": [],
                })
            } else if active.len() == 1 && active[0].1.is_empty() {
                json!({
                    "line_number": line_no,
                    "lot_code": active[0].0,
                })
            } else {
                let fallback_qty = self.lot_modal.line_quantity.as_str();
                let lots: Vec<Value> = active
                    .into_iter()
                    .map(|(c, q)| {
                        json!({
                            "lot_code": c,
                            "quantity": if q.is_empty() { fallback_qty } else { &q },
                        })
                    })
                    .collect();
                json!({
                    "line_number": line_no,
                    "lots": lots,
                })
            }
        };

        let input = json!({
            "company_id": record.company_id,
            "id": record.id,
            "revision": record.revision,
            "lines": [patch],
        });
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event: "save_delivery_lot",
            contract: "commerce.sales.delivery.update",
        };
        match self.contracts.submit(db, &call, input).await {
            Ok(_) => {
                self.lot_modal.open = false;
                self.lot_modal.errors.clear();
                self.flash = Some((StatusKind::Success, "Saved.".into()));
            }
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                let prefix = format!("Line {line_no}: ");
                self.lot_modal.errors = fields
                    .values()
                    .flatten()
                    .map(|msg| {
                        let stripped = msg.strip_prefix(&prefix).unwrap_or(msg).trim();
                        let mut chars = stripped.chars();
                        match chars.next() {
                            Some(first) => {
                                first.to_uppercase().collect::<String>() + chars.as_str()
                            }
                            None => String::new(),
                        }
                    })
                    .filter(|s| !s.is_empty())
                    .collect();
            }
            Err(e) => {
                self.lot_modal.errors = vec![contract_error_message(&e)];
            }
        }
        Ok(())
    }
}

pub(super) fn render_lot_modal(state: &DocState, record: &Record) -> Result<Html> {
    if state.kind != "delivery" || !state.lot_modal.open {
        return Ok(Html::EMPTY);
    }
    let modal = &state.lot_modal;
    let candidates = state.candidates_for_product(modal.product_id);
    let has_saved_lots = record.facts["lines"]
        .as_array()
        .and_then(|arr| {
            arr.iter()
                .find(|l| l["line_number"].as_i64() == Some(modal.line_number))
        })
        .is_some_and(|l| !extract_stored_line_lots(l).is_empty());

    let mut body = Html::EMPTY;
    for err in &modal.errors {
        body.push(&render(&Alert {
            kind: StatusKind::Error,
            body: Html::text(err),
            ..Alert::default()
        })?);
    }

    let split_count = modal.rows.len().max(1);
    let mut ui_rows = Vec::with_capacity(split_count);
    for (r, (code, qty)) in modal.rows.iter().enumerate() {
        let opts = build_lot_choices(&candidates, code);
        let lot_label = if split_count > 1 {
            format!("Lot {}", r + 1)
        } else {
            "Lot (optional)".into()
        };
        let qty_label = if split_count > 1 {
            format!("Lot {} quantity", r + 1)
        } else {
            "Lot quantity (optional)".into()
        };
        let combo = Combobox::new(format!("lot-modal-code-{r}"), format!("lot_edit[code_{r}]"))
            .label(lot_label)
            .placeholder("Oldest first")
            .options(opts)
            .value(encode_lot_choice(code))
            .create("new:", "Use lot");
        let qty_field = Field::in_form("lot_edit", &format!("qty_{r}"))
            .id(format!("lot-modal-qty-{r}"))
            .label(qty_label)
            .placeholder(if split_count > 1 {
                "Quantity"
            } else {
                "Full line quantity"
            })
            .value(qty.clone());
        ui_rows.push(CreateLotSplitUi {
            index: r,
            removable: split_count > 1,
            lot_combobox: combo,
            quantity_field: qty_field,
        });
    }

    body.push(&render(&LotModalBodyTemplate {
        line_number: modal.line_number,
        rows: &ui_rows,
        can_add: split_count < MAX_UI_SPLITS,
        has_saved_lots,
    })?);

    let mut actions = render(&Button {
        id: "delivery-lot-cancel",
        button_type: "button",
        event: "close_delivery_lots",
        body: Html::text("Cancel"),
        ..Button::default()
    })?;
    actions.push(&render(&Button {
        id: "delivery-lot-save",
        button_type: "submit",
        variant: ButtonVariant::Primary,
        working: "Saving…",
        body: Html::text("Save lots"),
        ..Button::default()
    })?);

    let form = render(&Form {
        id: "delivery-lot-form",
        event: "save_delivery_lot",
        change: false,
        class: "mt-4",
        body,
        actions,
    })?;

    let qty_display = format_quantity(&modal.line_quantity);
    let description = if modal.unit.is_empty() {
        format!("{} — {qty_display}", modal.description)
    } else {
        format!("{} — {qty_display} {}", modal.description, modal.unit)
    };
    let title = format!("Lots for line {}", modal.line_number);
    render(&Modal {
        id: "delivery-lot-modal",
        title: &title,
        cancel_event: "close_delivery_lots",
        width: ModalWidth::Narrow,
        description: &description,
        flash: None::<FlashMap<'_>>,
        body: form,
        ..Modal::default()
    })
}
