//! Customer and customer-group product price tiers.
use super::{
    groups::{get_customer_group, verify_customer},
    optional_date,
};
use crate::prepare::{decimal, integer, required, text};
use bilibi_agent_api::{Error, OperationClient, Result};
use bilibi_database::{Change, MutationTransaction};
use bilibi_records::Records;
use bilibi_tenancy::{PartyProofs, Scope};
use rust_decimal::{Decimal, RoundingStrategy};
use serde_json::{json, Value};
use std::str::FromStr;

#[derive(Clone, Debug)]
pub(crate) struct PriceTier {
    pub id: i64,
    pub target_kind: String,
    pub customer_kind: Option<String>,
    pub customer_id: Option<i64>,
    pub customer_code: Option<String>,
    pub group_id: Option<i64>,
    pub group_code: Option<String>,
    pub group_name: Option<String>,
    pub product_id: i64,
    pub currency_code: String,
    pub min_quantity: Option<String>,
    pub unit_price: String,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
    pub active: bool,
    pub revision: i64,
}
impl PriceTier {
    pub fn json(&self) -> Value {
        json!({
            "id": self.id,
            "target_kind": self.target_kind,
            "customer_kind": self.customer_kind,
            "customer_id": self.customer_id,
            "customer_code": self.customer_code,
            "group_id": self.group_id,
            "group_code": self.group_code,
            "group_name": self.group_name,
            "product_id": self.product_id,
            "currency_code": self.currency_code,
            "min_quantity": self.min_quantity,
            "unit_price": self.unit_price,
            "valid_from": self.valid_from,
            "valid_to": self.valid_to,
            "active": self.active,
            "revision": self.revision,
        })
    }
}

pub(crate) async fn list_price_tiers(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    product_id: Option<i64>,
    currency_code: &str,
    include_inactive: bool,
) -> bilibi_database::Result<Vec<PriceTier>> {
    let curr = currency_code.trim().to_ascii_uppercase();
    let rows = c
        .query(
            "SELECT t.id, t.target_kind, t.customer_kind, t.customer_id, t.customer_code, \
                    t.group_id, g.code, g.name, t.product_id, t.currency_code, \
                    t.min_quantity::text, t.unit_price::text, t.valid_from::text, t.valid_to::text, \
                    t.active, t.revision \
             FROM commerce_sales_price_tiers t \
             LEFT JOIN commerce_sales_customer_groups g \
               ON g.tenant_id=t.tenant_id AND g.company_id=t.company_id AND g.id=t.group_id \
             WHERE t.tenant_id=$1 AND t.company_id=$2 \
               AND ($3::bigint IS NULL OR t.product_id=$3) \
               AND ($4='' OR t.currency_code=$4) \
               AND ($5 OR t.active) \
             ORDER BY t.id DESC",
            &[&tenant, &company, &product_id, &curr, &include_inactive],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| PriceTier {
            id: r.get(0),
            target_kind: r.get(1),
            customer_kind: r.get(2),
            customer_id: r.get(3),
            customer_code: r.get(4),
            group_id: r.get(5),
            group_code: r.get(6),
            group_name: r.get(7),
            product_id: r.get(8),
            currency_code: r.get(9),
            min_quantity: r.get(10),
            unit_price: r.get(11),
            valid_from: r.get(12),
            valid_to: r.get(13),
            active: r.get(14),
            revision: r.get(15),
        })
        .collect())
}

pub(crate) async fn get_price_tier(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> bilibi_database::Result<Option<PriceTier>> {
    let row = c
        .query_opt(
            "SELECT t.id, t.target_kind, t.customer_kind, t.customer_id, t.customer_code, \
                    t.group_id, g.code, g.name, t.product_id, t.currency_code, \
                    t.min_quantity::text, t.unit_price::text, t.valid_from::text, t.valid_to::text, \
                    t.active, t.revision \
             FROM commerce_sales_price_tiers t \
             LEFT JOIN commerce_sales_customer_groups g \
               ON g.tenant_id=t.tenant_id AND g.company_id=t.company_id AND g.id=t.group_id \
             WHERE t.tenant_id=$1 AND t.company_id=$2 AND t.id=$3",
            &[&tenant, &company, &id],
        )
        .await?;
    Ok(row.map(|r| PriceTier {
        id: r.get(0),
        target_kind: r.get(1),
        customer_kind: r.get(2),
        customer_id: r.get(3),
        customer_code: r.get(4),
        group_id: r.get(5),
        group_code: r.get(6),
        group_name: r.get(7),
        product_id: r.get(8),
        currency_code: r.get(9),
        min_quantity: r.get(10),
        unit_price: r.get(11),
        valid_from: r.get(12),
        valid_to: r.get(13),
        active: r.get(14),
        revision: r.get(15),
    }))
}

pub(crate) struct PreparedTier {
    pub target_kind: String,
    pub customer_kind: Option<String>,
    pub customer_id: Option<i64>,
    pub customer_code: Option<String>,
    pub group_id: Option<i64>,
    pub product_id: i64,
    pub currency_code: String,
    pub min_quantity: Option<String>,
    pub unit_price: String,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
}

struct TierTerms {
    min_quantity: Option<String>,
    unit_price: String,
    valid_from: Option<String>,
    valid_to: Option<String>,
}

fn validate_tier_numbers_and_dates(v: &Value, minor_units: u32) -> Result<TierTerms> {
    let min_quantity = match v.get("min_quantity") {
        None | Some(Value::Null) => None,
        Some(raw) if raw.as_str().is_some_and(|s| s.trim().is_empty()) => None,
        Some(_) => Some(decimal(v, "min_quantity", true)?.to_string()),
    };
    let mut price = decimal(v, "unit_price", false)?;
    price = price.round_dp_with_strategy(minor_units, RoundingStrategy::MidpointAwayFromZero);
    price.rescale(minor_units);
    let valid_from = optional_date(v, "valid_from")?;
    let valid_to = optional_date(v, "valid_to")?;
    if let (Some(from), Some(to)) = (&valid_from, &valid_to) {
        if to < from {
            return Err(bilibi_agent_api::invalid(
                "valid_to",
                "Valid-to date must be on or after the valid-from date.",
            ));
        }
    }
    Ok(TierTerms {
        min_quantity,
        unit_price: price.to_string(),
        valid_from,
        valid_to,
    })
}

pub(crate) async fn preview_create_price_tier(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    v: &Value,
    records: &Records,
    parties: &PartyProofs,
    currencies: &bilibi_currency::Currencies,
    products: &bilibi_product::Products,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<PreparedTier> {
    let target_kind = required(v, "target_kind", 20)?;
    let (customer_kind, customer_id, customer_code, group_id) = match target_kind.as_str() {
        "customer" => {
            let ck = required(v, "customer_kind", 20)?;
            let cc = required(v, "customer_code", 255)?;
            let customer = verify_customer(c, scope, company, records, parties, &ck, &cc).await?;
            (
                Some(customer.kind),
                Some(customer.id),
                Some(customer.code),
                None,
            )
        }
        "group" => {
            let gid = integer(v, "group_id")?;
            let group = get_customer_group(c, scope.tenant(), company, gid)
                .await?
                .ok_or_else(|| {
                    bilibi_agent_api::invalid(
                        "group_id",
                        "Choose a customer group for this company.",
                    )
                })?;
            if !group.active {
                return Err(bilibi_agent_api::invalid(
                    "group_id",
                    "Activate this customer group before assigning a price tier.",
                ));
            }
            (None, None, None, Some(gid))
        }
        _ => {
            return Err(bilibi_agent_api::invalid(
                "target_kind",
                "Choose Customer or Customer group.",
            ));
        }
    };
    let product_id = integer(v, "product_id")?;
    let reference = records
        .check(c, scope, "product", &product_id.to_string())
        .await?
        .map_err(|e| bilibi_agent_api::invalid("product_id", e.message()))?;
    let product_id = reference
        .id
        .parse::<i64>()
        .map_err(|_| bilibi_database::Error::Internal)?;
    let sql = match tx {
        Some(tx) => tx.sql(),
        None => c.transaction().ok_or(bilibi_database::Error::Internal)?,
    };
    let _ = products.get(sql, scope, product_id).await?;
    let currency = currencies
        .get(sql, scope, text(v, "currency_code"))
        .await?
        .ok_or_else(|| bilibi_agent_api::invalid("currency_code", "Choose a known currency."))?;
    if currency.withdrawn {
        return Err(bilibi_agent_api::invalid(
            "currency_code",
            "This currency has been withdrawn; choose another.",
        ));
    }
    let terms = validate_tier_numbers_and_dates(v, currency.minor_units)?;
    Ok(PreparedTier {
        target_kind,
        customer_kind,
        customer_id,
        customer_code,
        group_id,
        product_id,
        currency_code: currency.code,
        min_quantity: terms.min_quantity,
        unit_price: terms.unit_price,
        valid_from: terms.valid_from,
        valid_to: terms.valid_to,
    })
}

pub(crate) async fn commit_create_price_tier(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    v: &Value,
    records: &Records,
    parties: &PartyProofs,
    currencies: &bilibi_currency::Currencies,
    products: &bilibi_product::Products,
) -> Result<PriceTier> {
    let p = preview_create_price_tier(
        tx.sql(),
        scope,
        company,
        v,
        records,
        parties,
        currencies,
        products,
        Some(tx),
    )
    .await?;
    currencies
        .check(tx, scope, &p.currency_code)
        .await?
        .map_err(|e| bilibi_agent_api::invalid("currency_code", e.message()))?;
    let tenant = scope.tenant();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "INSERT INTO commerce_sales_price_tiers \
                     (tenant_id, company_id, target_kind, customer_kind, customer_id, customer_code, \
                      group_id, product_id, currency_code, min_quantity, unit_price, valid_from, valid_to) \
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10::text::numeric, $11::text::numeric, $12::text::date, $13::text::date) \
                     RETURNING id, target_kind, customer_kind, customer_id, customer_code, group_id, \
                               product_id, currency_code, min_quantity::text, unit_price::text, \
                               valid_from::text, valid_to::text, active, revision",
                    &[
                        &tenant,
                        &company,
                        &p.target_kind,
                        &p.customer_kind,
                        &p.customer_id,
                        &p.customer_code,
                        &p.group_id,
                        &p.product_id,
                        &p.currency_code,
                        &p.min_quantity,
                        &p.unit_price,
                        &p.valid_from,
                        &p.valid_to,
                    ],
                )
                .await?;
            let saved = PriceTier {
                id: row.get(0),
                target_kind: row.get(1),
                customer_kind: row.get(2),
                customer_id: row.get(3),
                customer_code: row.get(4),
                group_id: row.get(5),
                group_code: None,
                group_name: None,
                product_id: row.get(6),
                currency_code: row.get(7),
                min_quantity: row.get(8),
                unit_price: row.get(9),
                valid_from: row.get(10),
                valid_to: row.get(11),
                active: row.get(12),
                revision: row.get(13),
            };
            let change = Change {
                kind: "commerce.sales.price_tier".into(),
                id: saved.id,
                old: json!({}),
                new: saved.json(),
            };
            Ok((saved, vec![change]))
        })
    })
    .await
    .map_err(Into::into)
}

pub(crate) async fn preview_update_price_tier(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    v: &Value,
    currencies: &bilibi_currency::Currencies,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<(
    PriceTier,
    Option<String>,
    String,
    Option<String>,
    Option<String>,
    bool,
)> {
    let id = integer(v, "id")?;
    let revision = integer(v, "revision")?;
    let old = get_price_tier(c, scope.tenant(), company, id)
        .await?
        .ok_or(Error::NotFound)?;
    if revision != old.revision {
        return Err(bilibi_agent_api::record_changed(old.revision));
    }
    let sql = match tx {
        Some(tx) => tx.sql(),
        None => c.transaction().ok_or(bilibi_database::Error::Internal)?,
    };
    let currency = currencies
        .get(sql, scope, &old.currency_code)
        .await?
        .ok_or(bilibi_database::Error::Internal)?;
    let mut merged = json!({
        "min_quantity": old.min_quantity,
        "unit_price": old.unit_price,
        "valid_from": old.valid_from,
        "valid_to": old.valid_to,
    });
    for field in ["min_quantity", "unit_price", "valid_from", "valid_to"] {
        if let Some(val) = v.get(field) {
            merged[field] = val.clone();
        }
    }
    let terms = validate_tier_numbers_and_dates(&merged, currency.minor_units)?;
    let active = v
        .get("active")
        .and_then(Value::as_bool)
        .unwrap_or(old.active);
    Ok((
        old,
        terms.min_quantity,
        terms.unit_price,
        terms.valid_from,
        terms.valid_to,
        active,
    ))
}

pub(crate) async fn commit_update_price_tier(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    v: &Value,
    currencies: &bilibi_currency::Currencies,
) -> Result<PriceTier> {
    let (old, min_quantity, unit_price, valid_from, valid_to, active) =
        preview_update_price_tier(tx.sql(), scope, company, v, currencies, Some(tx)).await?;
    let tenant = scope.tenant();
    let id = old.id;
    let group_code = old.group_code.clone();
    let group_name = old.group_name.clone();
    let before = old.json();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "UPDATE commerce_sales_price_tiers \
                     SET min_quantity=$4::text::numeric, unit_price=$5::text::numeric, \
                         valid_from=$6::text::date, valid_to=$7::text::date, active=$8, revision=revision+1 \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
                     RETURNING id, target_kind, customer_kind, customer_id, customer_code, group_id, \
                               product_id, currency_code, min_quantity::text, unit_price::text, \
                               valid_from::text, valid_to::text, active, revision",
                    &[&tenant, &company, &id, &min_quantity, &unit_price, &valid_from, &valid_to, &active],
                )
                .await?;
            let saved = PriceTier {
                id: row.get(0),
                target_kind: row.get(1),
                customer_kind: row.get(2),
                customer_id: row.get(3),
                customer_code: row.get(4),
                group_id: row.get(5),
                group_code,
                group_name,
                product_id: row.get(6),
                currency_code: row.get(7),
                min_quantity: row.get(8),
                unit_price: row.get(9),
                valid_from: row.get(10),
                valid_to: row.get(11),
                active: row.get(12),
                revision: row.get(13),
            };
            let change = Change {
                kind: "commerce.sales.price_tier".into(),
                id: saved.id,
                old: before,
                new: saved.json(),
            };
            Ok((saved, vec![change]))
        })
    })
    .await
    .map_err(Into::into)
}

/// Resolves the default unit price for a product line:
/// 1. Direct customer price tier matching `(product_id, currency_code, quantity, price_on)`
/// 2. Customer group price tier matching `(product_id, currency_code, quantity, price_on)`
/// 3. Core Product dated selling price for `(product_id, company, currency_code, price_on)`
#[allow(clippy::too_many_arguments)]
pub(crate) async fn resolve_unit_price(
    sql: &(impl tokio_postgres::GenericClient + Sync),
    scope: &Scope,
    company: i64,
    customer_kind: Option<&str>,
    customer_id: Option<i64>,
    product_id: i64,
    currency_code: &str,
    quantity: Decimal,
    price_on: &str,
    products: &bilibi_product::Products,
) -> Result<Option<Decimal>> {
    let on = price_on
        .parse::<bilibi_product::Date>()
        .map_err(|_| bilibi_agent_api::invalid("price_on", "Choose a pricing date."))?;
    if let (Some(ck), Some(cid)) = (customer_kind, customer_id) {
        let qty_str = quantity.to_string();
        let row = sql
            .query_opt(
                "SELECT t.unit_price::text \
                 FROM commerce_sales_price_tiers t \
                 WHERE t.tenant_id=$1 AND t.company_id=$2 AND t.product_id=$3 \
                   AND t.currency_code=$4 AND t.active=true \
                   AND (t.valid_from IS NULL OR t.valid_from <= $7::text::date) \
                   AND (t.valid_to IS NULL OR t.valid_to >= $7::text::date) \
                   AND (t.min_quantity IS NULL OR t.min_quantity <= $8::text::numeric) \
                   AND ( \
                     (t.target_kind='customer' AND t.customer_kind=$5 AND t.customer_id=$6) \
                     OR (t.target_kind='group' AND EXISTS ( \
                         SELECT 1 FROM commerce_sales_customer_groups g \
                         JOIN commerce_sales_customer_group_members m \
                           ON m.tenant_id=g.tenant_id AND m.company_id=g.company_id AND m.group_id=g.id \
                         WHERE g.tenant_id=t.tenant_id AND g.company_id=t.company_id \
                           AND g.id=t.group_id AND g.active=true \
                           AND m.customer_kind=$5 AND m.customer_id=$6 \
                     )) \
                   ) \
                 ORDER BY CASE WHEN t.target_kind='customer' THEN 0 ELSE 1 END ASC, \
                          COALESCE(t.min_quantity, 0) DESC, \
                          t.valid_from DESC NULLS LAST, \
                          t.unit_price ASC, \
                          t.id DESC \
                 LIMIT 1",
                &[&scope.tenant(), &company, &product_id, &currency_code, &ck, &cid, &price_on, &qty_str],
            )
            .await
            .map_err(bilibi_database::Error::from)?;
        if let Some(row) = row {
            let amount: String = row.get(0);
            let decimal =
                Decimal::from_str(&amount).map_err(|_| bilibi_database::Error::Internal)?;
            return Ok(Some(decimal));
        }
    }
    Ok(products
        .price(sql, scope, product_id, company, currency_code, on)
        .await?
        .map(|p| p.amount))
}
