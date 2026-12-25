//! Convert an accepted quotation into a draft sales order during `order.create`.
use crate::{
    catalog, custom,
    prepare::{apply_terms, currency, integer, text, Prepared},
    shipping, store, Record,
};
use bilibi_agent_api::{Error, OperationClient, Result};
use bilibi_custom_fields::CustomFields;
use bilibi_database::MutationTransaction;
use bilibi_records::Records;
use bilibi_tenancy::{PartyProofs, Scope};
use serde_json::{json, Value};

pub(crate) async fn load_source_quotation(
    c: &dyn OperationClient,
    scope: &Scope,
    co: i64,
    kind: &str,
    v: &Value,
) -> Result<Option<(i64, Record)>> {
    if v["quotation_id"].as_i64().is_some() && v["quotation_number"].as_i64().is_some() {
        return Err(bilibi_agent_api::invalid(
            "quotation_id",
            "Choose a quotation by its ID or its number, not both.",
        ));
    }
    if kind != "order"
        || (v["quotation_id"].as_i64().is_none() && v["quotation_number"].as_i64().is_none())
    {
        return Ok(None);
    }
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
        c.query_opt(
            "SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='quotation' AND number=$3",
            &[&scope.tenant(), &co, &number],
        )
        .await?
        .ok_or_else(|| {
            bilibi_agent_api::invalid("quotation_number", "That quotation is not available.")
        })?
        .try_get(0)
        .map_err(bilibi_database::Error::from)?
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
    if c.query_opt(
        "SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND quotation_id=$3",
        &[&scope.tenant(), &co, &id],
    )
    .await?
    .is_some()
    {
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
    if let Some(raw) = v.get("prices_include_tax").filter(|x| !x.is_null()) {
        let given = raw.as_bool().ok_or_else(|| {
            bilibi_agent_api::invalid("prices_include_tax", "Choose true or false.")
        })?;
        if given != quote.facts["prices_include_tax"].as_bool().unwrap_or(false) {
            return Err(bilibi_agent_api::invalid(
                "prices_include_tax",
                "This differs from the quotation. Clear it to use the quotation's value.",
            ));
        }
    }
    Ok(Some((id, quote)))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn finish_from_quotation(
    c: &dyn OperationClient,
    sql: &tokio_postgres::Transaction<'_>,
    scope: &Scope,
    co: i64,
    v: &Value,
    mut p: Prepared,
    id: i64,
    quote: Record,
    records: &Records,
    parties: &PartyProofs,
    currencies: &bilibi_currency::Currencies,
    custom_fields: &CustomFields,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<Prepared> {
    let customer = catalog::verify_customer(
        c,
        scope,
        co,
        records,
        parties,
        text(&quote.facts, "customer_kind"),
        text(&quote.facts, "customer_code"),
    )
    .await?;
    if text(v, "reference").chars().count() > 200 {
        return Err(bilibi_agent_api::invalid(
            "reference",
            "Use up to 200 characters.",
        ));
    }
    let curr = currency(sql, scope, text(&quote.facts, "currency_code"), currencies).await?;
    p.assigns_currency = Some(curr.code);
    let mut facts = quote.facts.clone();
    facts["customer_name"] = json!(customer.name);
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
    let carried = custom::carry_to_order(custom_fields, sql, scope, &quote.custom_fields).await?;
    let base_map = carried.as_object().cloned().unwrap_or_default();
    let patch = v
        .get("custom")
        .map(custom::parse_pairs)
        .transpose()?
        .unwrap_or_default();
    p.custom_fields =
        custom::validate_and_merge(custom_fields, sql, tx, scope, "order", &patch, &base_map)
            .await?;
    Ok(p)
}
