//! Worksheet rendering and `save_grid_lines` handling for draft quotations and sales orders.
use super::{
    contract_error_message, documents::DocState, format_money_with_currency,
    format_price_with_currency, format_quantity, render,
};
use crate::{contributions::PAGES, prepare::text, Record};
use askama::Template;
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Error, Result};
use bilibi_ports::TaxCode;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Badge, BadgeKind, Cell, Cluster, ColumnType, FlexColumn, FlexRow, FlexTable, Html, StatusKind,
    Worksheet, WorksheetColumn, WorksheetRow, WorksheetSummaryRow,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};

const META_PRODUCT_ID: &str = "product_id";
const META_PRODUCT_DESCRIPTION: &str = "product_description";

#[derive(Template)]
#[template(
    source = r#"<span class="block whitespace-pre-wrap">{{ text }}</span>"#,
    ext = "html"
)]
struct LineDescription<'a> {
    text: &'a str,
}

pub(super) fn render_tax_codes_strip(tax_codes: Option<&[TaxCode]>) -> Result<Html> {
    let Some(codes) = tax_codes else {
        return Ok(Html::EMPTY);
    };
    let mut parts = Vec::with_capacity(codes.len() + 1);
    for tc in codes {
        parts.push(render(&Badge {
            kind: BadgeKind::Neutral,
            dot: false,
            class: "",
            body: Html::text(&format!("{} {}%", tc.code, tc.rate.normalize())),
        })?);
    }
    if !codes.iter().any(|tc| tc.code.eq_ignore_ascii_case("NONE")) {
        parts.push(render(&Badge {
            kind: BadgeKind::Neutral,
            dot: false,
            class: "",
            body: Html::text("NONE 0%"),
        })?);
    }
    render(&Cluster { parts })
}

pub(super) fn render_lines_worksheet(
    record: &Record,
    lines: &[Value],
    default: Option<&TaxCode>,
    places: u32,
) -> Result<Html> {
    // Placeholders also appear on saved rows with blank cells. Only supply tax
    // when the worksheet promotes a new row, never as a hint on an existing one.
    let mut columns = vec![
        WorksheetColumn::text("description", "Description")
            .width("min-w-56")
            .placeholder("Type item or paste rows from Excel…")
            .multiline(),
        // Minimum widths, so a phone scrolls the grid instead of cutting cells off.
        WorksheetColumn::number("quantity", "Qty")
            .width("w-24 min-w-24")
            .default_value("1"),
        WorksheetColumn::text("unit", "Unit")
            .width("w-24 min-w-24")
            .placeholder("unit")
            .default_value("unit"),
        WorksheetColumn::number("unit_price", "Unit price")
            .width("w-28 min-w-28")
            .default_value("0.00")
            .decimals(4),
        WorksheetColumn::text("tax_code", "Tax code")
            .width("w-24 min-w-24")
            .default_value(default.map_or("NONE", |tax| tax.code.as_str())),
        WorksheetColumn::number("tax_rate", "Tax %")
            .placeholder("")
            .width("w-24 min-w-24")
            .default_value(
                default.map_or_else(|| "0".into(), |tax| tax.rate.normalize().to_string()),
            ),
    ];
    // The worksheet rounds each computed column before the next one reads it.
    // Match line::amounts, including half-cent ties where tax must round first.
    if record.facts["prices_include_tax"] == true {
        columns.extend([
            WorksheetColumn::computed("total", "Total", "quantity * unit_price"),
            WorksheetColumn::computed("tax_total", "Tax", "total * tax_rate / (100 + tax_rate)")
                .width("w-24"),
            WorksheetColumn::computed("subtotal", "Before tax", "total - tax_total").width("w-24"),
        ]);
    } else {
        columns.extend([
            WorksheetColumn::computed("subtotal", "Amount", "quantity * unit_price").width("w-24"),
            WorksheetColumn::computed("tax_total", "Tax", "subtotal * tax_rate / 100")
                .width("w-24"),
            WorksheetColumn::computed("total", "Total", "subtotal + tax_total"),
        ]);
    }
    let rows = lines
        .iter()
        .map(|l| {
            let description = text(l, "description");
            let mut row = WorksheetRow::new()
                .cell("description", description)
                .cell("quantity", text(l, "quantity"))
                .cell("unit", text(l, "unit"))
                .cell("unit_price", text(l, "unit_price"))
                .cell("tax_code", text(l, "tax_code"))
                .cell("tax_rate", text(l, "tax_rate"))
                .cell("subtotal", text(l, "subtotal"))
                .cell("tax_total", text(l, "tax_total"))
                .cell("total", text(l, "total"));
            if let Some(pid) = l["product_id"].as_i64().filter(|id| *id > 0) {
                row = row
                    .meta(META_PRODUCT_ID, pid.to_string())
                    .meta(META_PRODUCT_DESCRIPTION, description);
            }
            row
        })
        .collect();
    let summary = vec![
        WorksheetSummaryRow::new(
            "subtotal",
            "Subtotal",
            text(&record.facts, "subtotal"),
            "subtotal",
        ),
        WorksheetSummaryRow::new(
            "tax_total",
            "Tax",
            text(&record.facts, "tax_total"),
            "tax_total",
        ),
        WorksheetSummaryRow::new("total", "Total", text(&record.facts, "total"), "total")
            .emphasize(),
    ];
    let grid = Worksheet::new("document-lines", "save_grid_lines", columns, rows)
        .revision(record.revision)
        .summary(summary)
        .currency(text(&record.facts, "currency_code"), places)
        .readonly(false);
    render(&grid)
}

pub(super) fn render_lines_table(
    state: &DocState,
    record: &Record,
    lines: &[Value],
) -> Result<Html> {
    let kind = state.kind;
    let places = state.places;
    let currency = text(&record.facts, "currency_code");
    let editable_delivery_lots =
        kind == "delivery" && state.manage && crate::delivery_lots::can_edit_lots(record);
    let columns: &[(&str, &str, &str, bool)] = match kind {
        "delivery" => &[
            ("description", "Description", "Description", false),
            ("quantity", "Delivery quantity", "Qty", true),
            ("unit", "Unit", "Unit", false),
            ("lot", "Lot", "Lot", false),
            ("ordered_quantity", "Ordered", "Ordered", true),
        ],
        "return" => &[
            ("description", "Description", "Description", false),
            ("delivered_quantity", "Delivered", "Delivered", true),
            ("quantity", "Return quantity", "Return qty", true),
            ("unit", "Unit", "Unit", false),
            ("unit_price", "Unit price", "Unit price", true),
            ("total", "Total", "Total", true),
        ],
        "quotation" => &[
            ("description", "Description", "Description", false),
            ("quantity", "Quantity", "Qty", true),
            ("unit", "Unit", "Unit", false),
            ("unit_price", "Unit price", "Unit price", true),
            ("tax_code", "Tax code", "Tax code", false),
            ("tax_rate", "Tax %", "Tax %", true),
            ("tax_total", "Tax", "Tax", true),
            ("total", "Total", "Total", true),
        ],
        _ => &[
            ("description", "Description", "Description", false),
            ("quantity", "Ordered", "Ordered", true),
            ("shipped", "Shipped", "Shipped", true),
            ("delivered", "Delivered", "Delivered", true),
            ("remaining", "Remaining", "Remaining", true),
            ("available", "Available", "Available", true),
            ("returned", "Returned", "Returned", true),
            ("returnable", "Returnable", "Returnable", true),
            ("unit", "Unit", "Unit", false),
            ("unit_price", "Unit price", "Unit price", true),
            ("total", "Total", "Total", true),
        ],
    };
    let flex_columns = columns
        .iter()
        .map(|&(k, label, short, numeric)| {
            let mut col = FlexColumn::new(k, k, label)
                .short(short)
                .fixed()
                .unsortable();
            if numeric {
                col = col.typed(ColumnType::Decimal).right();
            }
            col
        })
        .collect();
    let mut rows: Vec<FlexRow> = lines
        .iter()
        .enumerate()
        .map(|(i, l)| {
            let mut row = FlexRow::new(i.to_string());
            for &(k, _, _, _) in columns {
                if k == "lot" {
                    row = row.slot(
                        k,
                        super::documents_lots::render_delivery_lot_cell(l, editable_delivery_lots)?,
                    );
                    continue;
                }
                let raw = text(l, k);
                // Render full multiline descriptions as a slot rather than
                // `Cell::text` (which emits `.truncate` and clamps to two lines
                // in sticky phone-table columns).
                if k == "description" && !raw.is_empty() {
                    row = row.slot(k, render(&LineDescription { text: raw })?);
                    continue;
                }
                let shown = match k {
                    "unit_price" => format_price_with_currency(raw, places, currency),
                    "total" | "tax_total" => format_money_with_currency(raw, currency),
                    "quantity" | "ordered_quantity" | "delivered_quantity" | "shipped"
                    | "delivered" | "remaining" | "available" | "returned" | "returnable"
                    | "tax_rate" => format_quantity(raw),
                    _ => raw.to_owned(),
                };
                row = row.cell(k, Cell::text(shown));
            }
            Ok(row)
        })
        .collect::<Result<Vec<_>>>()?;
    if !lines.is_empty() && kind != "delivery" {
        let mut total_row = FlexRow::new("total").total();
        for &(k, _, _, _) in columns {
            total_row = match k {
                "description" => total_row.cell(k, Cell::text("Total")),
                "tax_total" => total_row.cell(
                    k,
                    Cell::text(format_money_with_currency(
                        text(&record.facts, "tax_total"),
                        currency,
                    )),
                ),
                "total" => total_row.cell(
                    k,
                    Cell::text(format_money_with_currency(
                        text(&record.facts, "total"),
                        currency,
                    )),
                ),
                _ => total_row.slot(k, Html::EMPTY),
            };
        }
        rows.push(total_row);
    }
    let mut table = FlexTable::new("document-lines", flex_columns, rows).phone_table();
    let phone_cols: &[&str] = match kind {
        "quotation" => &["description", "quantity", "unit_price", "total"],
        "order" => &[
            "description",
            "quantity",
            "unit_price",
            "total",
            "shipped",
            "delivered",
        ],
        "return" => &[
            "description",
            "quantity",
            "unit_price",
            "total",
            "delivered_quantity",
        ],
        "delivery" => &["description", "quantity", "lot", "unit"],
        _ => &[],
    };
    if !phone_cols.is_empty() {
        table = table.phone_columns(phone_cols);
    }
    table.caption = "Lines";
    table.framed = false;
    render(&table)
}

/// Whether a submitted worksheet row still refers to the product recorded in
/// `_meta.product_description`.
///
/// Pasting or retyping a different item over an existing row leaves the DOM
/// row's `data-row-meta` attached. Keep `product_id` while the first line of
/// `description` matches the linked description (so edits to quantity, price,
/// unit, tax, or multiline notes below the item name keep the product link),
/// and unlink `product_id` when the item name itself is replaced or cleared.
fn preserves_product_link(description: &str, original_description: Option<&str>) -> bool {
    let first_line = description.lines().next().map(str::trim).unwrap_or("");
    if first_line.is_empty() {
        return false;
    }
    match original_description
        .and_then(|s| s.lines().next())
        .map(str::trim)
    {
        Some(orig) if !orig.is_empty() => first_line == orig,
        _ => true,
    }
}

fn row_product_id(row: &Value, description: &str) -> Option<i64> {
    let meta = row.get("_meta").and_then(Value::as_object)?;
    let raw = meta.get(META_PRODUCT_ID)?;
    if raw.is_null() || raw.as_str().is_some_and(|s| s.trim().is_empty()) {
        return None;
    }
    let original_description = meta
        .get(META_PRODUCT_DESCRIPTION)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    if !preserves_product_link(description, original_description) {
        return None;
    }
    // Forward malformed or non-positive `_meta.product_id` as 0 so the update
    // contract rejects tampered metadata rather than silently dropping it.
    Some(
        raw.as_str()
            .and_then(|s| s.trim().parse::<i64>().ok())
            .filter(|id| *id > 0)
            .unwrap_or(0),
    )
}

fn parse_grid_lines(raw_rows: &str, has_catalog: bool) -> Result<Vec<Value>> {
    let parsed: Vec<Value> = serde_json::from_str(raw_rows).map_err(|_| Error::Invalid)?;
    Ok(parsed
        .into_iter()
        .filter(|row| {
            !text(row, "description").trim().is_empty()
                || !text(row, "unit_price").trim().is_empty()
        })
        .map(|row| {
            let description = text(&row, "description").trim();
            let qty = text(&row, "quantity").trim();
            let unit = text(&row, "unit").trim();
            let price = text(&row, "unit_price").trim();
            let tax_code = text(&row, "tax_code").trim();
            let tax_rate = text(&row, "tax_rate").trim();
            let effective_code = if tax_code.is_empty() {
                "NONE"
            } else {
                tax_code
            };
            let mut line = json!({
                "description": description,
                "quantity": if qty.is_empty() { "1" } else { qty },
                "unit": if unit.is_empty() { "unit" } else { unit },
                "unit_price": if price.is_empty() { "0.00" } else { price },
                "tax_code": effective_code,
            });
            if !tax_rate.is_empty() {
                line["tax_rate"] = json!(tax_rate);
            } else if !has_catalog || effective_code.eq_ignore_ascii_case("NONE") {
                line["tax_rate"] = json!("0");
            }
            if let Some(product_id) = row_product_id(&row, description) {
                line["product_id"] = json!(product_id);
            }
            line
        })
        .collect())
}

fn stored_lines_match(record: &Record, lines: &[Value]) -> bool {
    let Some(stored) = record.facts["lines"].as_array() else {
        return false;
    };
    stored.len() == lines.len()
        && stored.iter().zip(lines).all(|(saved, submitted)| {
            let mut saved = crate::line_patch::copy_existing_line(saved);
            // The worksheet pads numbers for display. Compare their exact decimal values.
            for key in ["quantity", "unit_price", "tax_rate"] {
                if let (Ok(a), Ok(b)) = (
                    text(&saved, key).parse::<Decimal>(),
                    text(submitted, key).parse::<Decimal>(),
                ) {
                    if a == b {
                        saved[key] = submitted[key].clone();
                    }
                }
            }
            saved == *submitted
        })
}

impl DocState {
    pub(super) fn can_edit_draft_lines(&self, record: &Record) -> bool {
        self.manage
            && record.status == "draft"
            && matches!(self.kind, "quotation" | "order")
            && !crate::external::is_marked(record)
    }

    /// The refused lines stay in the grid as typed, so the wrong value can be
    /// corrected. Any later save of the document replaces them.
    pub(super) fn grid_lines(&self, record: &Record) -> Option<&Vec<Value>> {
        self.refused_lines
            .as_ref()
            .filter(|(revision, _)| *revision == record.revision && record.status == "draft")
            .map(|(_, lines)| lines)
    }

    pub(super) async fn save_grid_lines(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<bool> {
        let Some(record) = self.record.clone() else {
            return Ok(false);
        };
        if record.status != "draft" || !matches!(self.kind, "quotation" | "order") {
            return Ok(false);
        }
        let lines = parse_grid_lines(text(v, "rows"), self.tax_codes.is_some())?;
        // A remount can already see a write whose reply was lost. Never
        // resubmit old rows against a newer revision from that remount.
        if v.get("revision").is_some()
            && text(v, "revision").parse::<i64>().ok() != Some(record.revision)
        {
            if stored_lines_match(&record, &lines) {
                self.refused_lines = None;
                self.flash = None;
                return Ok(true);
            }
            self.flash = Some((
                StatusKind::Error,
                "Copy your edits before reloading the newer draft.".into(),
            ));
            return Ok(false);
        }
        let submit_lines = self.reprice_grid_lines(db, scope, &record, &lines).await?;
        let contract = if self.kind == "quotation" {
            "commerce.sales.quotation.update"
        } else {
            "commerce.sales.order.update"
        };
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event: "save_grid_lines",
            contract,
        };
        let input = json!({
            "company_id": record.company_id,
            "id": record.id,
            "revision": record.revision,
            "lines": &submit_lines,
        });
        match self.contracts.submit(db, &call, input).await {
            Ok(out) => {
                if super::documents_pricing::prices_changed(&lines, &out) {
                    self.grid_generation += 1;
                }
                self.flash = None;
                self.refused_lines = None;
                return Ok(true);
            }
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                let details = fields
                    .values()
                    .flatten()
                    .cloned()
                    .collect::<Vec<_>>()
                    .join(" ");
                self.refused_lines = Some((record.revision, lines));
                let msg = if details.is_empty() {
                    "Some line values could not be saved. Check the grid values.".into()
                } else {
                    format!("Some line values could not be saved. {details}")
                };
                self.flash = Some((StatusKind::Error, msg));
            }
            Err(e) => {
                self.flash = Some((StatusKind::Error, contract_error_message(&e)));
            }
        }
        Ok(false)
    }
}
