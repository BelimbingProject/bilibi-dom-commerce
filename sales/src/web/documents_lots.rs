//! Source-keyed delivery lot controls, searchable lot chooser, and structured
//! split-lot editor modal for draft and shipped delivery orders.
use super::{documents::DocState, format_quantity, render};
use crate::{prepare::text, Record, MODULE};
use askama::Template;
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{Choice, Combobox, Field, Html};
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    str::FromStr,
};

const PRODUCT_LOTS_PORT: &str = "factory/inventory.product_lots";
pub(super) const MAX_UI_SPLITS: usize = 25;

#[derive(Clone, Debug)]
pub(super) struct LotCandidate {
    pub(super) code: String,
    pub(super) detail: String,
}

#[derive(Serialize)]
struct PortLotsRequest<'a> {
    company_id: i64,
    product_ids: &'a [i64],
}

#[derive(Deserialize)]
struct PortLotItem {
    #[serde(default)]
    product_id: i64,
    lot_code: String,
    #[serde(default)]
    available_quantity: String,
    #[serde(default)]
    unit: String,
}

pub(super) struct CreateDeliveryLineUi {
    pub(super) order_line_number: i64,
    pub(super) quantity_field: Field,
    pub(super) splits: Vec<CreateLotSplitUi>,
    pub(super) can_add_split: bool,
}

pub(super) struct CreateLotSplitUi {
    pub(super) index: usize,
    pub(super) removable: bool,
    pub(super) lot_combobox: Combobox,
    pub(super) quantity_field: Field,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}<div class="flex items-center justify-between gap-1.5"><span class="flex flex-col gap-0.5">{% if empty %}<span class="whitespace-nowrap text-ink-faint">Oldest first</span>{% elif single %}<span class="whitespace-nowrap">{{ items[0].0 }}</span>{% else %}{% for item in items %}<span class="whitespace-nowrap">{{ item.0 }} · {{ item.1 }}</span>{% endfor %}{% endif %}</span>{% if editable %}<button type="button" id="edit-delivery-lot-{{ line_no }}" data-event="open_delivery_lots" data-line="{{ line_no }}" aria-label="Edit lots for line {{ line_no }}" title="Edit lots for line {{ line_no }}" class="{% call ui::icon_button_class(context=bilibi_ui::IconContext::Inline, kind=bilibi_ui::IconKind::Neutral, chrome=bilibi_ui::Chrome::Utilities, busy=false, class="size-6 shrink-0") %}{% endcall %}">{% call ui::icon(name="edit", class="size-3.5") %}{% endcall %}</button>{% endif %}</div>"#,
    ext = "html"
)]
struct DeliveryLotCell<'a> {
    line_no: i64,
    empty: bool,
    single: bool,
    items: &'a [(String, String)],
    editable: bool,
}

#[derive(Template)]
#[template(
    source = r#"{% import "components.html" as ui %}{% import "forms.html" as forms %}<div class="space-y-3">{% call forms::field_input(field=row.quantity_field) %}{% endcall %}<input type="hidden" name="form[{{ splits_key }}]" value="{{ row.splits.len() }}" />{% for split in row.splits.iter() %}<div class="grid gap-3 sm:grid-cols-2"><div>{% call forms::combobox(combo=split.lot_combobox) %}{% endcall %}</div><div class="flex items-start gap-2"><div class="min-w-0 flex-1">{% call forms::field_input(field=split.quantity_field) %}{% endcall %}</div>{% if split.removable %}<div class="pt-1">{% let rm_val = "remove_lot_split:{}:{}"|format(row.order_line_number, split.index) %}{% call ui::button(button_type="submit",name="intent",value=rm_val) %}Remove{% endcall %}</div>{% endif %}</div></div>{% endfor %}{% if row.can_add_split %}<div>{% let add_val = "add_lot_split:{}"|format(row.order_line_number) %}{% call ui::button(button_type="submit",name="intent",value=add_val) %}+ Split lot{% endcall %}</div>{% endif %}</div>"#,
    ext = "html"
)]
struct CreateDeliveryLineTemplate<'a> {
    row: &'a CreateDeliveryLineUi,
    splits_key: &'a str,
}

pub(super) fn encode_lot_choice(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("val:{trimmed}")
    }
}

pub(super) fn decode_lot_choice(raw: &str) -> String {
    raw.strip_prefix("val:")
        .or_else(|| raw.strip_prefix("new:"))
        .unwrap_or(raw)
        .trim()
        .to_owned()
}

pub(super) fn build_lot_choices(candidates: &[LotCandidate], current_code: &str) -> Vec<Choice> {
    let cur = current_code.trim();
    let mut out = Vec::with_capacity(candidates.len() + 1);
    if !cur.is_empty() && !candidates.iter().any(|c| c.code == cur) {
        out.push(Choice::new(cur, encode_lot_choice(cur)));
    }
    for item in candidates {
        let mut choice = Choice::new(&item.code, encode_lot_choice(&item.code));
        if !item.detail.is_empty() {
            choice = choice.detail(&item.detail);
        }
        out.push(choice);
    }
    out
}

pub(super) fn source_line_prefix(company_id: i64, order_id: i64, order_line_number: i64) -> String {
    format!("dl_{company_id}_{order_id}_{order_line_number}")
}

pub(super) fn extract_stored_line_lots(line: &Value) -> Vec<(String, String)> {
    if let Some(items) = line
        .get("lots")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
    {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let code = text(item, "lot_code").trim();
            if code.is_empty() {
                continue;
            }
            let raw_qty = text(item, "quantity").trim();
            let norm_qty = Decimal::from_str(raw_qty)
                .map(|d| d.normalize().to_string())
                .unwrap_or_else(|_| raw_qty.to_owned());
            out.push((code.to_owned(), norm_qty));
        }
        if !out.is_empty() {
            return out;
        }
    }
    let single = text(line, "lot_code").trim();
    if !single.is_empty() {
        let line_qty = Decimal::from_str(text(line, "quantity"))
            .map(|d| d.normalize().to_string())
            .unwrap_or_else(|_| text(line, "quantity").trim().to_owned());
        return vec![(single.to_owned(), line_qty)];
    }
    Vec::new()
}

pub(super) fn render_delivery_lot_cell(line: &Value, editable: bool) -> Result<Html> {
    let line_no = line["line_number"].as_i64().unwrap_or(1);
    let raw_items = extract_stored_line_lots(line);
    let line_qty = Decimal::from_str(text(line, "quantity"))
        .ok()
        .map(|d| d.normalize());
    let single = raw_items.len() == 1
        && Decimal::from_str(&raw_items[0].1)
            .ok()
            .map(|d| d.normalize())
            == line_qty;
    let formatted: Vec<(String, String)> = raw_items
        .into_iter()
        .map(|(code, qty)| (code, format_quantity(&qty)))
        .collect();
    render(&DeliveryLotCell {
        line_no,
        empty: formatted.is_empty(),
        single,
        items: &formatted,
        editable,
    })
}

impl DocState {
    pub(super) fn sync_loaded_source(
        &mut self,
        company_id: i64,
        record: &Record,
        qty_field: &str,
    ) -> Result<()> {
        let next_key = (company_id, record.id);
        let changed_source = self.loaded_source_key != Some(next_key);
        let keep_prefix = format!("dl_{company_id}_{}_", record.id);
        if changed_source {
            self.form.retain(|k, _| {
                (!k.starts_with("dl_") && !k.starts_with("line_")) || k.starts_with(&keep_prefix)
            });
            self.loaded_source_key = Some(next_key);
        }
        let lines = record.facts["lines"].as_array().ok_or(Error::Internal)?;
        self.line_count = lines.len();
        for (i, line) in lines.iter().enumerate() {
            let oln = line["line_number"].as_i64().unwrap_or((i + 1) as i64);
            let qty_key = format!("{}_qty", source_line_prefix(company_id, record.id, oln));
            if changed_source || !self.form.contains_key(&qty_key) {
                self.form.insert(qty_key, text(line, qty_field).to_owned());
            }
        }
        Ok(())
    }

    pub(super) fn handle_create_lot_split_intent(&mut self, scope: &Scope, intent: &str) -> bool {
        let Some(company) = self.writing_company(scope) else {
            return false;
        };
        let Some(source) = self.source.as_ref().filter(|r| r.company_id == company) else {
            return false;
        };
        if let Some(rest) = intent.strip_prefix("add_lot_split:") {
            if let Ok(oln) = rest.trim().parse::<i64>() {
                let prefix = source_line_prefix(company, source.id, oln);
                let splits_key = format!("{prefix}_splits");
                let cur = self
                    .form
                    .get(&splits_key)
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(1)
                    .clamp(1, MAX_UI_SPLITS);
                if cur < MAX_UI_SPLITS {
                    self.form.insert(splits_key, (cur + 1).to_string());
                }
                return true;
            }
        }
        if let Some(rest) = intent.strip_prefix("remove_lot_split:") {
            let mut parts = rest.split(':');
            if let (Some(oln_s), Some(idx_s)) = (parts.next(), parts.next()) {
                if let (Ok(oln), Ok(rm_idx)) = (oln_s.parse::<i64>(), idx_s.parse::<usize>()) {
                    let prefix = source_line_prefix(company, source.id, oln);
                    let splits_key = format!("{prefix}_splits");
                    let cur = self
                        .form
                        .get(&splits_key)
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(1)
                        .clamp(1, MAX_UI_SPLITS);
                    if cur > 1 && rm_idx < cur {
                        let mut kept = Vec::with_capacity(cur - 1);
                        for r in 0..cur {
                            let lot_k = format!("{prefix}_lot_{r}");
                            let qty_k = format!("{prefix}_lqty_{r}");
                            let lot_v = self.form.remove(&lot_k).unwrap_or_default();
                            let qty_v = self.form.remove(&qty_k).unwrap_or_default();
                            if r != rm_idx {
                                kept.push((lot_v, qty_v));
                            }
                        }
                        for (new_r, (lot_v, qty_v)) in kept.into_iter().enumerate() {
                            self.form.insert(format!("{prefix}_lot_{new_r}"), lot_v);
                            self.form.insert(format!("{prefix}_lqty_{new_r}"), qty_v);
                        }
                        self.form.insert(splits_key, (cur - 1).to_string());
                    }
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn build_source_lines_input(&self, company: i64) -> Vec<Value> {
        let Some(source) = self.source.as_ref().filter(|r| r.company_id == company) else {
            return Vec::new();
        };
        let Some(source_lines) = source.facts["lines"].as_array() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for (i, src_line) in source_lines.iter().enumerate() {
            let oln = src_line["line_number"].as_i64().unwrap_or((i + 1) as i64);
            let prefix = source_line_prefix(company, source.id, oln);
            let Some(raw_qty) = self.form.get(&format!("{prefix}_qty")) else {
                continue;
            };
            let quantity = raw_qty.trim();
            if quantity.is_empty() || Decimal::from_str(quantity).is_ok_and(|q| q.is_zero()) {
                continue;
            }
            let mut line = json!({
                "order_line_number": oln,
                "quantity": quantity,
            });
            if self.kind == "delivery" {
                let splits = self
                    .form
                    .get(&format!("{prefix}_splits"))
                    .and_then(|v| v.parse::<usize>().ok())
                    .unwrap_or(1)
                    .clamp(1, MAX_UI_SPLITS);
                let mut rows: Vec<(String, String)> = Vec::new();
                for r in 0..splits {
                    let raw_lot = self
                        .form
                        .get(&format!("{prefix}_lot_{r}"))
                        .map(String::as_str)
                        .unwrap_or("");
                    let code = decode_lot_choice(raw_lot);
                    let lqty = self
                        .form
                        .get(&format!("{prefix}_lqty_{r}"))
                        .map(|s| s.trim().to_owned())
                        .unwrap_or_default();
                    if code.is_empty() && lqty.is_empty() {
                        continue;
                    }
                    rows.push((code, lqty));
                }
                if rows.len() == 1 && rows[0].1.is_empty() {
                    line["lot_code"] = json!(rows[0].0);
                } else if !rows.is_empty() {
                    let lots: Vec<Value> = rows
                        .into_iter()
                        .map(|(code, lqty)| {
                            json!({
                                "lot_code": code,
                                "quantity": if lqty.is_empty() { quantity } else { &lqty },
                            })
                        })
                        .collect();
                    line["lots"] = Value::Array(lots);
                }
            }
            out.push(line);
        }
        out
    }

    pub(super) fn render_create_delivery_lines(&self, scope: &Scope) -> Result<Vec<Html>> {
        if !matches!(self.kind, "delivery" | "return") {
            return Ok(Vec::new());
        }
        let Some(company) = self.writing_company(scope) else {
            return Ok(Vec::new());
        };
        let Some(source) = self.source.as_ref().filter(|r| r.company_id == company) else {
            return Ok(Vec::new());
        };
        let Some(lines) = source.facts["lines"].as_array() else {
            return Ok(Vec::new());
        };
        let mut rendered = Vec::new();
        for (i, line) in lines.iter().enumerate() {
            let qty_key = if self.kind == "delivery" {
                "available"
            } else {
                "returnable"
            };
            if self.kind == "return"
                && Decimal::from_str(text(line, qty_key)).is_ok_and(|q| q <= Decimal::ZERO)
            {
                continue;
            }
            let oln = line["line_number"].as_i64().unwrap_or((i + 1) as i64);
            let prefix = source_line_prefix(company, source.id, oln);
            let label = format!("{} ({})", text(line, "description"), text(line, "unit"));
            let hint = if self.kind == "delivery" {
                format!(
                    "Ordered {}, shipped {}, delivered {}, available {} (blank or 0 skips).",
                    text(line, "quantity"),
                    text(line, "shipped"),
                    text(line, "delivered"),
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
            let qty_field_key = format!("{prefix}_qty");
            let quantity_field = Field::in_form("form", &qty_field_key)
                .label(&label)
                .value(self.form.get(&qty_field_key).cloned().unwrap_or_default())
                .hint(hint);

            if self.kind != "delivery" {
                let ui = CreateDeliveryLineUi {
                    order_line_number: oln,
                    quantity_field,
                    splits: Vec::new(),
                    can_add_split: false,
                };
                rendered.push(render(&CreateDeliveryLineTemplate {
                    row: &ui,
                    splits_key: "",
                })?);
                continue;
            }

            let pid = line["product_id"].as_i64().unwrap_or(0);
            let candidates = self.candidates_for_product(pid);
            let splits_key = format!("{prefix}_splits");
            let split_count = self
                .form
                .get(&splits_key)
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(1)
                .clamp(1, MAX_UI_SPLITS);
            let mut splits = Vec::with_capacity(split_count);
            for r in 0..split_count {
                let lot_key = format!("{prefix}_lot_{r}");
                let lqty_key = format!("{prefix}_lqty_{r}");
                let raw_val = self.form.get(&lot_key).map(String::as_str).unwrap_or("");
                let cur_code = decode_lot_choice(raw_val);
                let opts = build_lot_choices(&candidates, &cur_code);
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
                let combo = Combobox::new(format!("form_{lot_key}"), format!("form[{lot_key}]"))
                    .label(lot_label)
                    .placeholder("Oldest first")
                    .options(opts)
                    .value(encode_lot_choice(&cur_code))
                    .create("new:", "Use lot");
                let lqty_field = Field::in_form("form", &lqty_key)
                    .label(qty_label)
                    .placeholder(if split_count > 1 {
                        "Quantity"
                    } else {
                        "Full line quantity"
                    })
                    .value(self.form.get(&lqty_key).cloned().unwrap_or_default());
                splits.push(CreateLotSplitUi {
                    index: r,
                    removable: split_count > 1,
                    lot_combobox: combo,
                    quantity_field: lqty_field,
                });
            }
            let ui = CreateDeliveryLineUi {
                order_line_number: oln,
                quantity_field,
                splits,
                can_add_split: split_count < MAX_UI_SPLITS,
            };
            rendered.push(render(&CreateDeliveryLineTemplate {
                row: &ui,
                splits_key: &splits_key,
            })?);
        }
        Ok(rendered)
    }

    pub(super) fn candidates_for_product(&self, product_id: i64) -> Vec<LotCandidate> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        if product_id > 0 {
            if let Some(list) = self.lot_catalog.get(&product_id) {
                for item in list {
                    if seen.insert(item.code.clone()) {
                        out.push(item.clone());
                    }
                }
            }
        }
        if let Some(fallback) = self.lot_catalog.get(&0) {
            for item in fallback {
                if seen.insert(item.code.clone()) {
                    out.push(item.clone());
                }
            }
        }
        out
    }

    pub(super) async fn load_delivery_lot_choices(
        &mut self,
        db: &mut Db,
        scope: &Scope,
    ) -> Result<()> {
        self.lot_catalog.clear();
        if self.kind != "delivery" {
            return Ok(());
        }
        let target_company = if self.editing {
            self.writing_company(scope)
        } else {
            self.record
                .as_ref()
                .filter(|r| {
                    self.manage
                        && matches!(r.status.as_str(), "draft" | "shipped")
                        && !crate::external::is_marked(r)
                })
                .map(|r| r.company_id)
        };
        let Some(company) = target_company.filter(|id| *id > 0) else {
            return Ok(());
        };

        let mut product_set = BTreeMap::<i64, ()>::new();
        if let Some(src) = self.source.as_ref().filter(|r| r.company_id == company) {
            if let Some(lines) = src.facts["lines"].as_array() {
                for l in lines {
                    if let Some(pid) = l["product_id"].as_i64().filter(|id| *id > 0) {
                        product_set.insert(pid, ());
                    }
                }
            }
        }
        if let Some(rec) = self.record.as_ref().filter(|r| r.company_id == company) {
            if let Some(lines) = rec.facts["lines"].as_array() {
                for l in lines {
                    if let Some(pid) = l["product_id"].as_i64().filter(|id| *id > 0) {
                        product_set.insert(pid, ());
                    }
                }
            }
        }
        let product_ids: Vec<i64> = product_set.into_keys().collect();

        let client = db.get().await?;
        if self.sales.ports.available(PRODUCT_LOTS_PORT) && !product_ids.is_empty() {
            let req = PortLotsRequest {
                company_id: company,
                product_ids: &product_ids,
            };
            if let Ok(port_items) = self
                .sales
                .ports
                .call::<_, Vec<PortLotItem>>(&**client, scope, PRODUCT_LOTS_PORT, &req)
                .await
            {
                for item in port_items {
                    let code = item.lot_code.trim().to_owned();
                    if code.is_empty() {
                        continue;
                    }
                    let detail = if item.available_quantity.trim().is_empty() {
                        String::new()
                    } else if item.unit.trim().is_empty() {
                        format_quantity(&item.available_quantity)
                    } else {
                        format!(
                            "{} {}",
                            format_quantity(&item.available_quantity),
                            item.unit.trim()
                        )
                    };
                    self.push_lot_candidate(item.product_id.max(0), code, detail);
                }
            }
        }

        let rows = client
            .query(
                "SELECT COALESCE(product_id, 0)::bigint AS pid, lot_code \
                 FROM ( \
                   SELECT CASE WHEN (line->>'product_id') ~ '^[0-9]+$' THEN (line->>'product_id')::bigint ELSE 0 END AS product_id, \
                          btrim(lot_elem->>'lot_code') AS lot_code, \
                          d.id AS sort_id \
                   FROM commerce_sales_documents d \
                   CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(d.facts->'lines')='array' THEN d.facts->'lines' ELSE '[]'::jsonb END) AS line \
                   CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(line->'lots')='array' THEN line->'lots' ELSE '[]'::jsonb END) AS lot_elem \
                   WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.kind='delivery' AND d.status<>'cancelled' AND NOT d.packing_lot_review \
                   UNION ALL \
                   SELECT COALESCE(p.product_id, 0), btrim(p.lot_code), p.id \
                   FROM commerce_sales_packing_parts p \
                   WHERE p.tenant_id=$1 AND p.company_id=$2 AND p.lot_code IS NOT NULL \
                     AND char_length(btrim(p.lot_code)) BETWEEN 1 AND 255 \
                 ) known \
                 WHERE lot_code IS NOT NULL AND lot_code <> '' \
                 ORDER BY sort_id DESC \
                 LIMIT 100",
                &[&scope.tenant(), &company],
            )
            .await?;
        for row in rows {
            let pid: i64 = row.get(0);
            let code: String = row.get(1);
            self.push_lot_candidate(pid.max(0), code, String::new());
        }
        Ok(())
    }

    fn push_lot_candidate(&mut self, product_id: i64, code: String, detail: String) {
        let entry = self.lot_catalog.entry(product_id).or_default();
        if entry.len() < 50 && !entry.iter().any(|c| c.code == code) {
            entry.push(LotCandidate { code, detail });
        }
    }
}

pub(super) fn render_source_order_link(
    framed: bool,
    order_id: Option<i64>,
    order_number: &str,
) -> Result<Html> {
    if order_number.is_empty() {
        return Ok(Html::text("—"));
    }
    let label = format!("#{order_number}");
    if let Some(id) = order_id.filter(|id| *id > 0) {
        let href = format!("/commerce/sales-orders/{id}");
        return render(&bilibi_ui::RecordLink {
            workspace: framed,
            kind: MODULE,
            record_id: &id.to_string(),
            href: &href,
            class: "",
            body: Html::text(&label),
        });
    }
    Ok(Html::text(&label))
}
