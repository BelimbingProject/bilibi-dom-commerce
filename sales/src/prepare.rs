//! All business validation and exact arithmetic live here, shared by preview
//! and commit. Product references and trade terms resolve under the company lock.
use crate::{catalog, custom, line, shipping, store, Record};
use bilibi_agent_api::{Error, OperationClient, Result};
use bilibi_custom_fields::CustomFields;
use bilibi_database::MutationTransaction;
use bilibi_records::Records;
use bilibi_tenancy::{PartyProofs, Scope};
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{json, Map, Value};
use std::str::FromStr;

pub(crate) fn text<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default().trim()
}
pub(crate) fn integer(v: &Value, k: &str) -> Result<i64> {
    v[k].as_i64()
        .filter(|i| *i > 0)
        .ok_or_else(|| bilibi_agent_api::invalid(k, "Choose a valid record."))
}
pub(crate) fn optional_text(v: &Value, k: &str, max: usize) -> Result<Option<String>> {
    let s = match v.get(k) {
        None | Some(Value::Null) => return Ok(None),
        Some(_) => text(v, k),
    };
    if s.is_empty() {
        return Ok(None);
    }
    if s.chars().count() > max {
        return Err(bilibi_agent_api::invalid(
            k,
            format!("Use up to {max} characters."),
        ));
    }
    if s.contains('\0') {
        return Err(bilibi_agent_api::invalid(
            k,
            "Remove unsupported characters.",
        ));
    }
    Ok(Some(s.into()))
}
pub(crate) fn required(v: &Value, k: &str, max: usize) -> Result<String> {
    optional_text(v, k, max)?
        .ok_or_else(|| bilibi_agent_api::invalid(k, format!("Enter a {}.", k.replace('_', " "))))
}
pub(crate) fn decimal(v: &Value, k: &str, positive: bool) -> Result<Decimal> {
    let s = required(v, k, 30)?;
    let mut d = Decimal::from_str(&s)
        .map_err(|_| bilibi_agent_api::invalid(k, "Enter a decimal number."))?;
    if d.scale() > 4 {
        d = d.normalize();
    }
    if d.scale() > 4
        || d < Decimal::ZERO
        || (positive && d == Decimal::ZERO)
        || d > Decimal::from(999_999_999_i64)
    {
        return Err(bilibi_agent_api::invalid(
            k,
            if positive {
                "Enter a quantity above zero, with up to four decimals."
            } else {
                "Enter a price of zero or more, with up to four decimals."
            },
        ));
    }
    Ok(d)
}
pub(crate) fn money(d: Decimal, places: u32) -> Decimal {
    let mut d = d.round_dp_with_strategy(places, RoundingStrategy::MidpointAwayFromZero);
    d.rescale(places);
    d
}
pub(crate) fn date(v: &Value, k: &str) -> Result<String> {
    let s = required(v, k, 10)?;
    if s.len() != 10 || jiff::civil::Date::from_str(&s).is_err() {
        return Err(bilibi_agent_api::invalid(k, "Enter a date as YYYY-MM-DD."));
    }
    Ok(s)
}
/// Today where `company` is.
pub(crate) async fn today(
    client: &dyn bilibi_tenancy::ProofClient,
    scope: &Scope,
    company: i64,
) -> bilibi_database::Result<String> {
    let company = bilibi_party_ids::OrganisationId::new(company)
        .map_err(|_| bilibi_database::Error::Invalid)?;
    Ok(bilibi_datetime::company_today(client, scope, Some(company))
        .await?
        .to_string())
}

pub(crate) struct Prepared {
    pub company: i64,
    pub kind: String,
    pub code: String,
    pub old: Option<Record>,
    pub facts: Value,
    pub shipping: Value,
    pub custom_fields: Value,
    pub target: String,
    pub reason: String,
    pub quotation: Option<i64>,
    /// The currency a new or updated document takes, for the commit's `check`.
    pub assigns_currency: Option<String>,
    /// Set only when a loader creates an order or delivery from another system.
    pub external: Option<crate::external::Mark>,
}
impl Prepared {
    pub fn review(&self) -> Value {
        json!({
            "company_id": self.company,
            "kind": self.kind,
            "number": (!self.code.is_empty()).then_some(self.code.as_str()),
            "code": self.code,
            "before": self.old.as_ref().map(Record::snapshot),
            "facts": self.facts,
            "shipping": self.shipping,
            "custom_fields": self.custom_fields,
            "status": self.target,
            "reason": self.reason,
            "quotation_id": self.quotation
        })
    }
}

pub(crate) async fn currency(
    sql: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    code: &str,
    currencies: &bilibi_currency::Currencies,
) -> Result<bilibi_currency::Currency> {
    let currency = currencies
        .get(sql, scope, code)
        .await?
        .ok_or_else(|| bilibi_agent_api::invalid("currency_code", "Choose a known currency."))?;
    if currency.withdrawn {
        return Err(bilibi_agent_api::invalid(
            "currency_code",
            "This currency has been withdrawn; choose another.",
        ));
    }
    Ok(currency)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_lines(
    c: &dyn OperationClient,
    sql: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    co: i64,
    customer_kind: &str,
    customer_id: i64,
    currency_code: &str,
    places: u32,
    price_on: &str,
    input: &[Value],
    records: &Records,
    products: &bilibi_product::Products,
    tax: crate::tax::TaxContext<'_>,
) -> Result<(Vec<Value>, Decimal, Decimal)> {
    let catalog = tax.load_catalog(sql, scope, co, input.len()).await?;
    let mut preserved = crate::tax::TaxPreservation::new(tax.existing);
    let mut lines = Vec::new();
    let mut subtotal = Decimal::ZERO;
    let mut tax_total = Decimal::ZERO;
    for (i, line) in input.iter().enumerate() {
        let mut source = line.clone();
        let mut product_code = Value::Null;
        let mut product_id = match line.get("product_id") {
            None | Some(Value::Null) => None,
            Some(_) => Some(integer(line, "product_id")?),
        };
        let quantity = decimal(&source, "quantity", true)?;
        if let Some(id) = product_id {
            let reference = records
                .check(c, scope, "product", &id.to_string())
                .await?
                .map_err(|e| bilibi_agent_api::invalid("lines", e.message()))?;
            let id = reference
                .id
                .parse::<i64>()
                .map_err(|_| bilibi_database::Error::Internal)?;
            product_id = Some(id);
            let product = products.get(sql, scope, id).await?;
            if text(&source, "description").is_empty() {
                source["description"] = json!(product.name);
            }
            if text(&source, "unit").is_empty() {
                source["unit"] = json!(product.base_unit);
            }
            if text(&source, "unit_price").is_empty() {
                let price = catalog::resolve_unit_price(
                    sql,
                    scope,
                    co,
                    Some(customer_kind),
                    Some(customer_id),
                    id,
                    currency_code,
                    quantity,
                    price_on,
                    products,
                )
                .await?
                .ok_or_else(|| {
                    bilibi_agent_api::invalid(
                        "lines",
                        "This product has no price for the customer, selling company, currency and pricing date. Enter a unit price or add a price in Products or Customer prices.",
                    )
                })?;
                source["unit_price"] = json!(price.to_string());
            }
            product_code = json!(product.code);
        }
        let price = line::unit_price(&source, places)?;
        let raw_code = optional_text(&source, "tax_code", 50)?;
        let supplied_rate = crate::tax::parse_optional_rate(&source)?;
        let preserve = preserved.take(i, raw_code.as_deref(), supplied_rate);
        let (tax_code, rate) =
            crate::tax::resolve_line(raw_code, supplied_rate, catalog.as_deref(), preserve)?;
        let net = money(
            quantity.checked_mul(price).ok_or_else(|| {
                bilibi_agent_api::invalid("lines", "The line amount is too large.")
            })?,
            places,
        );
        let tax = money(net * rate / Decimal::from(100), places);
        subtotal += net;
        tax_total += tax;
        lines.push(json!({
            "line_number": i + 1,
            "product_id": product_id,
            "product_code": product_code,
            "description": required(&source, "description", 500)?,
            "unit": required(&source, "unit", 80)?,
            "quantity": quantity.to_string(),
            "unit_price": price.to_string(),
            "tax_code": tax_code,
            "tax_rate": rate.to_string(),
            "subtotal": net.to_string(),
            "tax_total": tax.to_string(),
            "total": (net + tax).to_string(),
        }));
    }
    Ok((lines, subtotal, tax_total))
}

pub(crate) use catalog::apply_terms;

pub(crate) async fn prepare(
    c: &dyn OperationClient,
    scope: &Scope,
    v: &Value,
    action: &str,
    records: &Records,
    parties: &PartyProofs,
    currencies: &bilibi_currency::Currencies,
    products: &bilibi_product::Products,
    custom_fields: &CustomFields,
    ports: &bilibi_ports::Ports,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<Prepared> {
    let co = integer(v, "company_id")?;
    let kind = if action.starts_with("quotation") {
        "quotation"
    } else if action.starts_with("delivery") {
        "delivery"
    } else if action.starts_with("return") {
        "return"
    } else {
        "order"
    };
    let mut p = Prepared {
        company: co,
        kind: kind.into(),
        code: String::new(),
        old: None,
        facts: json!({}),
        shipping: json!({}),
        custom_fields: json!({}),
        target: "draft".into(),
        reason: String::new(),
        quotation: None,
        assigns_currency: None,
        external: None,
    };

    if action.ends_with("transition")
        || action.ends_with("update")
        || action == "order.update_shipping"
    {
        let old = if action.ends_with("transition") {
            crate::plan_refs::resolve_document(c, scope.tenant(), co, kind, v).await?
        } else {
            store::get(c, scope.tenant(), co, kind, integer(v, "id")?)
                .await?
                .ok_or(Error::NotFound)?
        };
        if integer(v, "revision")? != old.revision {
            return Err(bilibi_agent_api::record_changed(old.revision));
        }
        p.code = old.code.clone();
        p.facts = old.facts.clone();
        p.shipping = old.shipping.clone();
        p.custom_fields = old.custom_fields.clone();
        p.target = old.status.clone();
        p.old = Some(old);
    }

    if kind == "delivery" {
        return crate::delivery::prepare(c, scope, v, p, parties, tx).await;
    }
    if kind == "return" {
        return crate::returns::prepare(c, scope, v, p, parties, currencies, tx).await;
    }

    if action == "order.update_shipping" {
        let old = p.old.as_ref().ok_or(Error::NotFound)?;
        shipping::check_editable_status(&old.status)?;
        if crate::external::is_marked(old) {
            return Err(bilibi_agent_api::invalid(
                "shipping",
                "Shipping details cannot be updated on a sales order loaded from another system.",
            ));
        }
        if old.status == "confirmed" && shipping::is_fully_delivered(c, scope, co, old).await? {
            return Err(bilibi_agent_api::invalid(
                "status",
                "This sales order is already fully delivered.",
            ));
        }
        p.shipping = shipping::merge(&old.shipping, v)?;
        p.target = old.status.clone();
        return Ok(p);
    }

    if action.ends_with("transition") {
        let old = p.old.as_ref().ok_or(Error::NotFound)?;
        if kind == "order" && crate::external::is_marked(old) {
            return Err(crate::external::master("status"));
        }
        let to = required(v, "status", 20)?;
        if kind == "quotation" {
            let today = today(c, scope, co).await?;
            crate::transitions::check_quotation(
                &old.status,
                &to,
                text(&old.facts, "valid_until"),
                &today,
            )?;
        } else {
            crate::transitions::check_order(&old.status, &to)?;
        }
        if ((kind == "quotation" && matches!(to.as_str(), "sent" | "accepted"))
            || (kind == "order" && to == "confirmed"))
            && !old.facts["lines"].as_array().is_some_and(|a| !a.is_empty())
        {
            let msg = match (kind, to.as_str()) {
                ("quotation", "accepted") => {
                    "Add at least one line before accepting this quotation."
                }
                ("quotation", _) => "Add at least one line before sending this quotation.",
                _ => "Add at least one line before confirming this sales order.",
            };
            return Err(bilibi_agent_api::invalid("lines", msg));
        }
        if kind == "order"
            && to == "cancelled"
            && crate::delivery::has_active(c, scope, co, old.id).await?
        {
            return Err(bilibi_agent_api::invalid(
                "status",
                "Cancel draft deliveries first. An order with shipped or delivered quantities cannot be cancelled.",
            ));
        }
        p.reason = if to == "cancelled" || to == "rejected" {
            required(v, "reason", 500)?
        } else {
            text(v, "reason").to_owned()
        };
        if p.reason.chars().count() > 500 {
            return Err(bilibi_agent_api::invalid(
                "reason",
                "Use up to 500 characters.",
            ));
        }
        p.target = to;
        return Ok(p);
    }

    let sql = match tx {
        Some(tx) => tx.sql(),
        None => c.transaction().ok_or(bilibi_database::Error::Internal)?,
    };

    if action.ends_with("update") {
        let old = p.old.as_ref().ok_or(Error::NotFound)?.clone();
        if crate::external::is_marked(&old) {
            return Err(crate::external::master("status"));
        }
        if old.status != "draft" {
            return Err(bilibi_agent_api::invalid(
                "status",
                "Only draft documents can be edited.",
            ));
        }
        let customer_kind = if v.get("customer_kind").is_some_and(|x| !x.is_null()) {
            required(v, "customer_kind", 20)?
        } else {
            text(&old.facts, "customer_kind").to_owned()
        };
        let customer_code = if v.get("customer_code").is_some_and(|x| !x.is_null()) {
            required(v, "customer_code", 255)?
        } else {
            text(&old.facts, "customer_code").to_owned()
        };
        let customer = catalog::verify_customer(
            c,
            scope,
            co,
            records,
            parties,
            &customer_kind,
            &customer_code,
        )
        .await?;
        let (customer_kind, customer_id, customer_code, customer_name) =
            (customer.kind, customer.id, customer.code, customer.name);

        let old_curr = text(&old.facts, "currency_code");
        let new_curr = if v.get("currency_code").is_some_and(|x| !x.is_null()) {
            text(v, "currency_code")
        } else {
            old_curr
        };
        let curr = currency(sql, scope, new_curr, currencies).await?;
        let currency_changed = curr.code != old_curr;
        if v.get("currency_code").is_some_and(|x| !x.is_null()) {
            p.assigns_currency = Some(curr.code.clone());
        }
        let places = curr.minor_units;

        let price_on = if v.get("price_on").is_some_and(|x| !x.is_null()) {
            let val = text(v, "price_on");
            if val.is_empty() {
                today(c, scope, co).await?
            } else {
                date(v, "price_on")?
            }
        } else {
            text(&old.facts, "price_on").to_owned()
        };
        let _ = price_on
            .parse::<bilibi_product::Date>()
            .map_err(|_| bilibi_agent_api::invalid("price_on", "Choose a pricing date."))?;

        let reference = match v.get("reference") {
            None => text(&old.facts, "reference").to_owned(),
            Some(Value::Null) => String::new(),
            Some(_) => {
                let r = text(v, "reference");
                if r.chars().count() > 200 {
                    return Err(bilibi_agent_api::invalid(
                        "reference",
                        "Use up to 200 characters.",
                    ));
                }
                r.to_owned()
            }
        };

        let valid_until = if kind == "quotation" {
            let d = if v.get("valid_until").is_some_and(|x| !x.is_null()) {
                date(v, "valid_until")?
            } else {
                text(&old.facts, "valid_until").to_owned()
            };
            if v.get("valid_until").is_some_and(|x| !x.is_null()) && d < today(c, scope, co).await?
            {
                return Err(bilibi_agent_api::invalid(
                    "valid_until",
                    "Choose today or a later date.",
                ));
            }
            Some(d)
        } else {
            None
        };

        let (lines, subtotal, tax_total) =
            if let Some(raw_lines) = v.get("lines").filter(|x| !x.is_null()) {
                let input = raw_lines
                    .as_array()
                    .filter(|a| a.len() <= 100)
                    .ok_or_else(|| bilibi_agent_api::invalid("lines", "Use up to 100 lines."))?;
                let existing = old.facts["lines"]
                    .as_array()
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let tax_ctx = crate::tax::TaxContext {
                    ports,
                    existing: crate::tax::ExistingLines::Bag(existing),
                };
                resolve_lines(
                    c,
                    sql,
                    scope,
                    co,
                    &customer_kind,
                    customer_id,
                    &curr.code,
                    places,
                    &price_on,
                    input,
                    records,
                    products,
                    tax_ctx,
                )
                .await?
            } else {
                let existing = old.facts["lines"]
                    .as_array()
                    .cloned()
                    .ok_or(bilibi_database::Error::Internal)?;
                if currency_changed && !existing.is_empty() {
                    return Err(bilibi_agent_api::invalid(
                        "lines",
                        "Provide lines when changing the document currency.",
                    ));
                }
                let sub = Decimal::from_str(text(&old.facts, "subtotal"))
                    .map_err(|_| bilibi_database::Error::Internal)?;
                let tax = Decimal::from_str(text(&old.facts, "tax_total"))
                    .map_err(|_| bilibi_database::Error::Internal)?;
                (existing, sub, tax)
            };

        let mut facts = old.facts.clone();
        facts["customer_kind"] = json!(customer_kind);
        facts["customer_id"] = json!(customer_id);
        facts["customer_code"] = json!(customer_code);
        facts["customer_name"] = json!(customer_name);
        facts["currency_code"] = json!(curr.code);
        facts["price_on"] = json!(price_on);
        facts["valid_until"] = json!(valid_until);
        facts["reference"] = json!(reference);
        facts["lines"] = json!(lines);
        facts["subtotal"] = json!(money(subtotal, places).to_string());
        facts["tax_total"] = json!(money(tax_total, places).to_string());
        facts["total"] = json!(money(subtotal + tax_total, places).to_string());

        let held_incoterm = old.facts["incoterm_code"].as_str();
        let held_payment = old.facts["payment_term_code"].as_str();
        apply_terms(
            c,
            scope.tenant(),
            co,
            v,
            &mut facts,
            held_incoterm,
            held_payment,
        )
        .await?;
        if kind == "quotation" {
            let changed = customer_kind != text(&old.facts, "customer_kind")
                || Some(customer_id) != old.facts["customer_id"].as_i64();
            catalog::apply_contact(c, scope, v, &mut facts, records, parties, changed).await?;
        }
        p.facts = facts;

        if kind == "order" {
            if let Some(patch) = v.get("shipping") {
                p.shipping = shipping::merge(&old.shipping, patch)?;
            }
        }

        if let Some(raw_custom) = v.get("custom") {
            let patch = custom::parse_pairs(raw_custom)?;
            let current = old.custom_fields.as_object().cloned().unwrap_or_default();
            p.custom_fields =
                custom::validate_and_merge(custom_fields, sql, tx, scope, kind, &patch, &current)
                    .await?;
        }
        p.target = "draft".into();
        return Ok(p);
    }

    // Create quotation or sales order
    if v["quotation_id"].as_i64().is_some() && v["quotation_number"].as_i64().is_some() {
        return Err(bilibi_agent_api::invalid(
            "quotation_id",
            "Choose a quotation by its ID or its number, not both.",
        ));
    }
    let mut from_quote = None;
    if kind == "order"
        && (v["quotation_id"].as_i64().is_some() || v["quotation_number"].as_i64().is_some())
    {
        crate::external::refuse_quotation_order(v)?;
        if v.get("customer_code").is_some_and(|x| !x.is_null())
            || v.get("lines").is_some_and(|x| !x.is_null())
        {
            return Err(bilibi_agent_api::invalid(
                "quotation_id",
                "An order from a quotation uses that quotation's customer and lines. Remove the customer and lines, or clear the quotation.",
            ));
        }
        let id = if v["quotation_id"].as_i64().is_some() {
            integer(v, "quotation_id")?
        } else {
            let number = integer(v, "quotation_number")?;
            c.query_opt("SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='quotation' AND number=$3",&[&scope.tenant(),&co,&number]).await?.ok_or_else(||bilibi_agent_api::invalid("quotation_number","That quotation is not available."))?.try_get(0).map_err(bilibi_database::Error::from)?
        };
        let quote = store::get(c, scope.tenant(), co, "quotation", id)
            .await?
            .ok_or(Error::NotFound)?;
        if quote.status != "accepted" {
            return Err(bilibi_agent_api::invalid(
                "quotation_id",
                "Choose an accepted quotation.",
            ));
        }
        if c.query_opt("SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND quotation_id=$3",&[&scope.tenant(),&co,&id]).await?.is_some() {
            return Err(bilibi_agent_api::invalid(
                "quotation_id",
                "A sales order already exists for this quotation.",
            ));
        }
        for field in ["currency_code", "customer_kind", "price_on"] {
            let given = text(v, field);
            if !given.is_empty() && given != text(&quote.facts, field) {
                return Err(bilibi_agent_api::invalid(
                    field,
                    "This differs from the quotation. Clear it to use the quotation's value.",
                ));
            }
        }
        from_quote = Some((id, quote));
    }

    let (customer_kind, customer_code) = match &from_quote {
        Some((_, q)) => (
            text(&q.facts, "customer_kind").to_owned(),
            text(&q.facts, "customer_code").to_owned(),
        ),
        None => (
            required(v, "customer_kind", 20)?,
            required(v, "customer_code", 255)?,
        ),
    };
    let customer = catalog::verify_customer(
        c,
        scope,
        co,
        records,
        parties,
        &customer_kind,
        &customer_code,
    )
    .await?;
    let (customer_kind, customer_id, customer_code, customer_name) =
        (customer.kind, customer.id, customer.code, customer.name);

    if let Some((id, quote)) = from_quote {
        if text(v, "reference").chars().count() > 200 {
            return Err(bilibi_agent_api::invalid(
                "reference",
                "Use up to 200 characters.",
            ));
        }
        let curr = currency(sql, scope, text(&quote.facts, "currency_code"), currencies).await?;
        p.assigns_currency = Some(curr.code);
        let mut facts = quote.facts.clone();
        facts["customer_name"] = json!(customer_name);
        if !text(v, "reference").is_empty() || v.get("reference").is_some() {
            facts["reference"] = json!(text(v, "reference"));
        }
        facts["quotation_id"] = json!(id);
        apply_terms(c, scope.tenant(), co, v, &mut facts, None, None).await?;
        p.facts = facts;
        p.quotation = Some(id);
        if let Some(patch) = v.get("shipping") {
            p.shipping = shipping::merge(&json!({}), patch)?;
        }
        let carried =
            custom::carry_to_order(custom_fields, sql, scope, &quote.custom_fields).await?;
        let base_map = carried.as_object().cloned().unwrap_or_default();
        let patch = v
            .get("custom")
            .map(custom::parse_pairs)
            .transpose()?
            .unwrap_or_default();
        p.custom_fields =
            custom::validate_and_merge(custom_fields, sql, tx, scope, kind, &patch, &base_map)
                .await?;
        return Ok(p);
    }

    let curr = currency(sql, scope, text(v, "currency_code"), currencies).await?;
    p.assigns_currency = Some(curr.code.clone());
    let places = curr.minor_units;
    let price_on = if text(v, "price_on").is_empty() {
        today(c, scope, co).await?
    } else {
        date(v, "price_on")?
    };
    let _ = price_on
        .parse::<bilibi_product::Date>()
        .map_err(|_| bilibi_agent_api::invalid("price_on", "Choose a pricing date."))?;
    let empty = Vec::new();
    let input = match v.get("lines") {
        None | Some(Value::Null) => empty.as_slice(),
        Some(raw) => raw
            .as_array()
            .filter(|a| a.len() <= 100)
            .map(Vec::as_slice)
            .ok_or_else(|| bilibi_agent_api::invalid("lines", "Use up to 100 lines."))?,
    };
    let (lines, subtotal, tax_total) = resolve_lines(
        c,
        sql,
        scope,
        co,
        &customer_kind,
        customer_id,
        &curr.code,
        places,
        &price_on,
        input,
        records,
        products,
        crate::tax::TaxContext {
            ports,
            existing: crate::tax::ExistingLines::None,
        },
    )
    .await?;

    let valid_until = if kind == "quotation" {
        let d = date(v, "valid_until")?;
        if d < today(c, scope, co).await? {
            return Err(bilibi_agent_api::invalid(
                "valid_until",
                "Choose today or a later date.",
            ));
        }
        Some(d)
    } else {
        None
    };
    if text(v, "reference").chars().count() > 200 {
        return Err(bilibi_agent_api::invalid(
            "reference",
            "Use up to 200 characters.",
        ));
    }
    let mut facts = json!({
        "customer_kind": customer_kind,
        "customer_id": customer_id,
        "customer_code": customer_code,
        "customer_name": customer_name,
        "currency_code": curr.code,
        "price_on": price_on,
        "valid_until": valid_until,
        "reference": text(v, "reference"),
        "incoterm_code": Value::Null,
        "incoterm_description": Value::Null,
        "payment_term_code": Value::Null,
        "payment_term_description": Value::Null,
        "payment_term_rule_kind": Value::Null,
        "payment_term_net_days": Value::Null,
        "lines": lines,
        "subtotal": money(subtotal, places).to_string(),
        "tax_total": money(tax_total, places).to_string(),
        "total": money(subtotal + tax_total, places).to_string(),
    });
    if kind == "quotation" {
        facts["contact_id"] = Value::Null;
        facts["contact_code"] = Value::Null;
        facts["contact_name"] = Value::Null;
        catalog::apply_contact(c, scope, v, &mut facts, records, parties, false).await?;
    }
    apply_terms(c, scope.tenant(), co, v, &mut facts, None, None).await?;
    p.facts = facts;

    if kind == "order" {
        if let Some(patch) = v.get("shipping") {
            p.shipping = shipping::merge(&json!({}), patch)?;
        }
    }
    let patch = v
        .get("custom")
        .map(custom::parse_pairs)
        .transpose()?
        .unwrap_or_default();
    p.custom_fields =
        custom::validate_and_merge(custom_fields, sql, tx, scope, kind, &patch, &Map::new())
            .await?;
    crate::external::apply_create(v, kind, false, &mut p)?;
    Ok(p)
}
