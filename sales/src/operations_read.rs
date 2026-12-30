//! Agent read operations and workflow guide for quotations, sales orders,
//! delivery orders and sales returns.
use crate::{
    delivery, plan_refs,
    prepare::{integer, text},
    returns, store, Record, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Error, Guide, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, DEFINITIONS,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

fn path_for_kind(kind: &str) -> &'static str {
    match kind {
        "quotation" => "/commerce/quotations",
        "delivery" => "/commerce/delivery-orders",
        "return" => "/commerce/sales-returns",
        _ => "/commerce/sales-orders",
    }
}

fn document_json(record: &Record) -> Value {
    let mut v = record.snapshot();
    v["company_id"] = json!(record.company_id);
    v["url"] = json!(format!("{}/{}", path_for_kind(&record.kind), record.id));
    v
}

struct DocumentRead {
    kind: &'static str,
    action: &'static str,
}

impl ReadHandler for DocumentRead {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = integer(v, "company_id")?;
            // The page proves the work company. A write adds the issuing-company
            // sentence; a read stays on the same refusal as the page.
            if company < 1 {
                return Err(Error::NotFound);
            }
            if self.action == "by_item" {
                let end = if v.get("end").is_some() {
                    let date = crate::prepare::date(v, "end")?;
                    Some(crate::by_item::parse_date(&date).ok_or_else(|| {
                        bilibi_agent_api::invalid("end", "Choose a date between 0002 and 9998.")
                    })?)
                } else {
                    None
                };
                let page = v["page"].as_i64().unwrap_or(1).clamp(1, 1_000_000);
                let report =
                    crate::by_item::read(c, s, company, end, v["monthly"] == true, page).await?;
                return Ok(json!(report).into());
            }
            bilibi_company::authorize_work_target(c, s, company, VIEW).await?;
            match self.action {
                "list" => {
                    let search = text(v, "search");
                    let status = text(v, "status");
                    let page = v["page"].as_i64().unwrap_or(1).clamp(1, 1_000_000);
                    let page_size = v["page_size"].as_i64().unwrap_or(25).clamp(1, 100);
                    let offset = (page - 1) * page_size;
                    let companies = [company];
                    let total =
                        store::count(c, s.tenant(), &companies, self.kind, search, status).await?;
                    let records = store::list(
                        c,
                        s.tenant(),
                        &companies,
                        self.kind,
                        search,
                        status,
                        page_size,
                        offset,
                    )
                    .await?;
                    let items: Vec<Value> = records.iter().map(document_json).collect();
                    Ok(json!({
                        "items": items,
                        "total": total,
                        "page": page,
                        "page_size": page_size,
                    })
                    .into())
                }
                "get" => {
                    let mut record =
                        plan_refs::resolve_document(c, s.tenant(), company, self.kind, v).await?;
                    if self.kind == "order" {
                        delivery::progress(c, s, company, &mut record).await?;
                        returns::progress(c, s, company, &mut record).await?;
                    }
                    let history = store::history(c, s.tenant(), company, record.id).await?;
                    let mut out = document_json(&record);
                    out["history"] = json!(history);
                    Ok(out.into())
                }
                _ => Err(Error::NotFound),
            }
        })
    }
}

struct TaxCodesRead;

impl ReadHandler for TaxCodesRead {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = integer(v, "company_id")?;
            if company < 1 {
                return Err(Error::NotFound);
            }
            // Authorize the company before invoking the optional tax-code port.
            bilibi_company::authorize_work_target(c, s, company, VIEW).await?;
            let ports = &crate::operations::services()?.ports;
            let listed = if let Some(tx) = c.transaction() {
                ports.tax_codes(tx, s, company).await?
            } else {
                let sql = c.sql_client().await?;
                ports.tax_codes(sql, s, company).await?
            };
            let (catalog_mounted, items) = match listed {
                Some(codes) => (
                    true,
                    codes
                        .into_iter()
                        .map(|tc| {
                            json!({
                                "code": tc.code,
                                "rate": tc.rate.normalize().to_string(),
                                "name": tc.name,
                            })
                        })
                        .collect::<Vec<_>>(),
                ),
                None => (false, Vec::new()),
            };
            Ok(json!({
                "company_id": company,
                "catalog_mounted": catalog_mounted,
                "items": items,
            })
            .into())
        })
    }
}

fn tax_codes_list_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1}
        }
    })
}

fn tax_codes_output_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "catalog_mounted", "items"],
        "properties": {
            "company_id": {"type": "integer"},
            "catalog_mounted": {
                "type": "boolean",
                "description": "True when tax codes are installed (for example from Finance) and line tax codes are validated against this list; false when Commerce uses free-text tax codes."
            },
            "items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["code", "rate", "name"],
                    "properties": {
                        "code": {"type": "string"},
                        "rate": {"type": "string", "description": "Percentage rate as an exact decimal string (for example \"6\" or \"8\")."},
                        "name": {"type": "string"}
                    }
                }
            }
        }
    })
}

fn list_schema(statuses: &[&str]) -> Value {
    let mut allowed: Vec<&str> = statuses.to_vec();
    allowed.push("");
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "search": {"type": "string", "maxLength": 200},
            "status": {"type": "string", "enum": allowed},
            "page": {"type": "integer", "minimum": 1, "maximum": 1000000},
            "page_size": {"type": "integer", "minimum": 1, "maximum": 100}
        }
    })
}

fn get_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1, "description": "Internal record ID (or pass number instead)."},
            "number": {"type": "string", "maxLength": 32, "description": "User-facing document number (e.g. \"2\" or \"#2\") when id is omitted."}
        }
    })
}

fn quotation_list_schema() -> Value {
    list_schema(&["draft", "sent", "accepted", "rejected", "expired"])
}

fn order_list_schema() -> Value {
    list_schema(&[
        "draft",
        "confirmed",
        "to_deliver",
        "delivered",
        "finished",
        "cancelled",
    ])
}

fn delivery_list_schema() -> Value {
    list_schema(&["draft", "shipped", "delivered", "finished", "cancelled"])
}

fn return_list_schema() -> Value {
    list_schema(&["draft", "received", "cancelled"])
}

fn record_output_schema(kind: &str, with_history: bool) -> Value {
    let mut properties = json!({
        "id": {"type": "integer", "description": "Internal record ID."},
        "number": {"type": "string", "description": "User-facing document number for this document kind and company."},
        "code": {"type": "string", "description": "User-facing document number as text (same value as number)."},
        "revision": {"type": "integer"},
        "kind": {"type": "string", "enum": [kind]},
        "company_id": {"type": "integer"},
        "status": {"type": "string"},
        "external_source": {"type": "string"},
        "external_reference": {"type": "string"},
        "external_on": {"type": "string"},
        "facts": {"type": "object"},
        "url": {"type": "string"}
    });
    if kind == "order" {
        properties["shipping"] = json!({"type": "object"});
    }
    if matches!(kind, "quotation" | "order") {
        properties["custom_fields"] = json!({"type": "object"});
    }
    let mut required = vec![
        "id",
        "number",
        "code",
        "revision",
        "kind",
        "company_id",
        "status",
        "facts",
        "url",
    ];
    if with_history {
        properties["history"] = json!({"type": "array", "items": {"type": "object"}});
        required.push("history");
    }
    json!({
        "type": "object",
        "required": required,
        "properties": properties
    })
}

fn read_output_schema(kind: &str, action: &str) -> Value {
    if action == "list" {
        json!({
            "type": "object",
            "required": ["items", "total", "page", "page_size"],
            "properties": {
                "items": {"type": "array", "items": record_output_schema(kind, false)},
                "total": {"type": "integer"},
                "page": {"type": "integer"},
                "page_size": {"type": "integer"}
            }
        })
    } else {
        record_output_schema(kind, true)
    }
}

const QUOTATION_GUIDE: &str = "\
Quotations move draft -> sent -> accepted | rejected | expired. A draft quotation can also be recorded directly as accepted or rejected while valid_until has not passed.

Creating a draft: call commerce.sales.quotation.create with company_id, customer_kind (company or person), customer_code (existing Core code), currency_code (ISO 4217), and valid_until (YYYY-MM-DD, today or later where the company is). company_id is the issuing company you can sell from; a customer or unseen company is refused on company_id. Optional header fields: contact_id (active Core person ID, affiliated with the customer company when customer_kind is company), reference, price_on, incoterm_code, payment_term_code, custom.

Duplicating a quotation or copying a sales order to a quotation: call commerce.sales.quotation.duplicate (from any quotation) or commerce.sales.order.copy_to_quotation (from any sales order) with company_id and id to copy its header defaults, lines and active custom fields into a new draft quotation with a fresh number and revision 1. Optionally override target_company_id, customer_kind + customer_id (or customer_code), contact_id (cleared when switching customers unless provided), price_on, valid_until (reuses source if still current, else 30 days ahead), reference, incoterm_code, payment_term_code or custom. Returns id, number and record.

Lines are optional on a draft (0 to 100 lines): omit lines or pass [] to open an empty draft. To add, update, or remove individual lines without resending untouched lines, call commerce.sales.quotation.patch_lines (or commerce.sales.order.patch_lines for draft sales orders) with company_id, id, current revision, and changes (each entry has action: add, update, or remove; update and remove target a 1-based line_number and preserve all omitted fields including product_id; add appends or inserts at insert_at). Supplying lines on commerce.sales.quotation.update or commerce.sales.order.update replaces the entire line list — omitting an existing line removes it; omit lines on .update when editing only header fields. Each line takes quantity (positive decimal string), optional tax_code, optional or required tax_rate (0 to 100 decimal string), and either product_id (resolves description, unit and unit_price from customer price tiers or Core selling prices) or typed description, unit and unit_price. unit_price holds up to 4 decimals and is kept as entered, so a price per 100 or 1000 is entered divided (12.50 per 1000 is \"0.0125\"); the line subtotal is quantity x unit_price rounded half away from zero to the currency's places, and tax and totals follow from it. Call commerce.sales.tax_codes.list with company_id to check whether a company tax-code catalog is mounted (catalog_mounted: true) and see active codes and rates. When a catalog is mounted, new or tax-changed lines must use an active code from that catalog (matched case-insensitively and normalized to the catalog code) with its matching rate, or blank/NONE with rate 0; omitting tax_rate auto-fills the matched code's rate (or 0 for blank/NONE). When no catalog is mounted (catalog_mounted: false), free-text tax codes and rates are stored as entered (blank/NONE still requires rate 0). Existing untouched lines with legacy or deactivated codes stay readable, saveable, and convertible.

Emailing and printing a quotation: call commerce.sales.quotation.send_email with company_id and id (plus optional revision, to, subject and body) to queue an email to the customer with the rendered quotation PDF attached (downloadable at /commerce/quotations/{id}/pdf). Omitting to uses the quotation's linked contact email or customer email; omitting subject or body renders the commerce.sales.quotation_email template. Emailing a draft transitions it to sent; emailing an already-sent quotation resends it. Both require at least one line and an unexpired valid_until.

Manual status transitions: call commerce.sales.quotation.transition with company_id, id (or user-facing number such as \"2\" or \"#2\"), current revision, and status (sent, accepted, rejected or expired; reason is required for rejected). Setting status to sent via quotation.transition ONLY updates the status manually (for example when you delivered the quotation outside Bilibi) and does NOT send an email—use commerce.sales.quotation.send_email to email the customer. Moving draft -> sent or accepted requires at least one line and a valid_until date that has not passed. A draft quotation can also be recorded as rejected without first marking it sent, as long as valid_until has not passed. An accepted quotation can be copied once into a sales order via commerce.sales.order.create with quotation_id or quotation_number (omit customer and lines). Direct draft sales orders also allow zero lines and require at least one line before draft -> confirmed.

Single-plan chaining with $ref: you can create, edit, and transition documents in one atomic plan using 1-based {\"$ref\": \"N.id\"} placeholders (where step 1 is index 0). For example: step 1 commerce.sales.quotation.create (revision starts at 1), step 2 commerce.sales.quotation.transition with id: {\"$ref\": \"1.id\"}, revision: 1, status: \"sent\" (advances revision to 2), step 3 commerce.sales.quotation.transition with id: {\"$ref\": \"1.id\"}, revision: 2, status: \"accepted\" (advances revision to 3), step 4 commerce.sales.order.create with quotation_id: {\"$ref\": \"1.id\"}, step 5 commerce.sales.order.transition with id: {\"$ref\": \"4.id\"}, revision: 1, status: \"confirmed\", step 6 commerce.sales.delivery.create with order_id: {\"$ref\": \"4.id\"} (lines may optionally set lot_code or lots, or omit them for oldest lot first; while still a draft, commerce.sales.delivery.update can adjust or clear line lots), step 7 commerce.sales.delivery.transition with id: {\"$ref\": \"6.id\"}, revision: 1, status: \"shipped\" (and optionally step 8 with revision: 2, status: \"delivered\"). Each mutating step (.update, .patch_lines, .update_shipping, .transition) increments that document's revision by 1; pass the expected revision for each step. Stale revisions return record_changed with current_revision.

When Finance is mounted and direct invoicing is enabled, call commerce.sales.document.invoice with company_id, kind (quotation or order), id and revision. Check invoice.document_id for the linked invoice. Wait for any pending request on either document before requesting an invoice for the same sale. A quotation and its sales order share a linked invoice when the customer, currency, tax, totals and billed lines match the saved terms sent to Finance. If the sales order differs from the invoiced quotation, credit the quotation invoice, then invoice the sales order in Receivables. If the quotation differs from the invoiced sales order, open the sales order to review its invoice. Earlier invoices without saved terms stay linked to their original document. The delivery invoice operation is finance.receivables.sales_delivery.invoice. Undo records a sales return. Give back any cash payment, refund card payments at the terminal and refund QR payments through the QR provider.

Document numbers and reading back: quotation.create, quotation.duplicate, order.copy_to_quotation, order.create, delivery.create and return.create return both id (internal record ID for update, transition, get and $ref links) and number (user-facing document number for that kind and company, distinct from id because document kinds share one ID sequence), plus record. Use commerce.sales.quotation.list and commerce.sales.quotation.get (and the matching .list / .get operations for order, delivery and return) under commerce.sales.view. Both .get and .transition accept either id or user-facing number (such as \"2\" or \"#2\", not both). Each returned record includes id, number, code, revision, status, facts, and url for direct deep-linking.";

macro_rules! read_op {
    ($key:literal, $title:literal, $summary:literal, $keywords:expr, $schema:ident, $kind:literal, $action:literal) => {
        Operation {
            key: $key,
            title: $title,
            summary: $summary,
            keywords: $keywords,
            capability: VIEW,
            input: $schema,
            output: || read_output_schema($kind, $action),
            handler: Handler::Read(&DocumentRead {
                kind: $kind,
                action: $action,
            }),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "commerce/sales.document_reads",
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        },
        &Definitions {
            operations: &[
                Operation {
                    key: "commerce.sales.by_item",
                    title: "Sales by item",
                    summary: "Confirmed orders (excluding orders loaded from another system) less received returns, before tax, by item, unit and currency. Seven days ending on end (default today), or the calendar year containing end by month. Dates use company time. Missing periods are zero. Ordered by product_id, then typed lines, unit and currency. Follow has_more for the next 50 items.",
                    keywords: &["sales","commerce","item","product","quantity","monthly","daily","counter"],
                    capability: VIEW,
                    input: || json!({"type":"object","required":["company_id"],"properties":{
                        "company_id":{"type":"integer","minimum":1},
                        "end":{"type":"string","description":"YYYY-MM-DD"},
                        "monthly":{"type":"boolean"},
                        "page":{"type":"integer","minimum":1,"maximum":1000000}
                    }}),
                    output: || json!({"type":"object","properties":{
                        "company_id":{"type":"integer"}, "dates":{"type":"array","items":{"type":"string"}},
                        "monthly":{"type":"boolean"},"page":{"type":"integer"},"has_more":{"type":"boolean"},
                        "items":{"type":"array","items":{"type":"object","properties":{
                            "product_id":{"type":["integer","null"]},"product_code":{"type":["string","null"]},
                            "description":{"type":"string"},"unit":{"type":"string"},"currency_code":{"type":"string"},
                            "quantity":{"type":"string"},"sales":{"type":"string"},
                            "periods":{"type":"object","description":"Period start date to quantity and sales as decimal strings."}
                        }}}
                    }}),
                    handler: Handler::Read(&DocumentRead{kind:"order",action:"by_item"}),
                    channels: Channels::Every,
                    step_up: &[],
                },
                read_op!(
                    "commerce.sales.quotation.list",
                    "List quotations",
                    "List quotations for a selling company, optionally filtered by search text or status.",
                    &["sales", "commerce", "quotation", "quote", "list"],
                    quotation_list_schema,
                    "quotation",
                    "list"
                ),
                read_op!(
                    "commerce.sales.quotation.get",
                    "Read a quotation",
                    "Read a single quotation with its facts, lines, custom fields, status history and deep-link URL.",
                    &["sales", "commerce", "quotation", "quote", "get", "read"],
                    get_schema,
                    "quotation",
                    "get"
                ),
                read_op!(
                    "commerce.sales.order.list",
                    "List sales orders",
                    "List sales orders for a selling company, optionally filtered by search text or status.",
                    &["sales", "commerce", "order", "list", "open orders", "what have customers ordered"],
                    order_list_schema,
                    "order",
                    "list"
                ),
                read_op!(
                    "commerce.sales.order.get",
                    "Read a sales order",
                    "Read a single sales order with its facts, lines, delivery and return progress, shipping metadata, custom fields, history and deep-link URL.",
                    &["sales", "commerce", "order", "get", "read"],
                    get_schema,
                    "order",
                    "get"
                ),
                read_op!(
                    "commerce.sales.delivery.list",
                    "List delivery orders",
                    "List delivery orders for a selling company, optionally filtered by search text or status.",
                    &["sales", "commerce", "delivery", "list"],
                    delivery_list_schema,
                    "delivery",
                    "list"
                ),
                read_op!(
                    "commerce.sales.delivery.get",
                    "Read a delivery order",
                    "Read a single delivery order with its facts, lines, status history and deep-link URL.",
                    &["sales", "commerce", "delivery", "get", "read"],
                    get_schema,
                    "delivery",
                    "get"
                ),
                read_op!(
                    "commerce.sales.return.list",
                    "List sales returns",
                    "List sales returns for a selling company, optionally filtered by search text or status.",
                    &["sales", "commerce", "return", "list"],
                    return_list_schema,
                    "return",
                    "list"
                ),
                read_op!(
                    "commerce.sales.return.get",
                    "Read a sales return",
                    "Read a single sales return with its facts, lines, status history and deep-link URL.",
                    &["sales", "commerce", "return", "get", "read"],
                    get_schema,
                    "return",
                    "get"
                ),
                Operation {
                    key: "commerce.sales.tax_codes.list",
                    title: "List company tax codes",
                    summary: "List active tax codes and rates for a selling company, or report catalog_mounted: false when free-text tax codes apply.",
                    keywords: &[
                        "sales",
                        "commerce",
                        "tax",
                        "tax_code",
                        "tax_codes",
                        "rate",
                        "catalog",
                        "list",
                    ],
                    capability: VIEW,
                    input: tax_codes_list_schema,
                    output: tax_codes_output_schema,
                    handler: Handler::Read(&TaxCodesRead),
                    channels: Channels::Every,
                    step_up: &[],
                },
            ],
            guides: &[Guide {
                key: "commerce.sales.quotation",
                title: "Quotations and sales document workflow",
                summary: "Create draft quotations (including zero-line drafts), edit lines with optional tax codes, request an invoice from a quotation, order or delivery, and read back saved documents.",
                keywords: &["commerce", "sales", "quotation", "quote", "order", "delivery", "invoice", "draft", "sent"],
                capability: VIEW,
                body: QUOTATION_GUIDE,
            }],
        },
    )
}
