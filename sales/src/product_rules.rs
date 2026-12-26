//! Per-product counter selling rules (`default_tax_code`).
use crate::{
    counter_settings::check_company_writable,
    operations::services,
    prepare::{integer, optional_text},
    tax, MANAGE, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Handler, Operation, OperationClient, OperationFuture, ReadHandler,
    Result, WriteHandler, DEFINITIONS,
};
use bilibi_database::{Change, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const PRODUCT_RULE_LIST_OP: &str = "commerce.sales.product_rule.list";
pub(crate) const PRODUCT_RULE_SAVE_OP: &str = "commerce.sales.product_rule.save";

#[derive(Clone, Debug)]
pub(crate) struct ProductRule {
    pub id: i64,
    pub product_id: i64,
    pub default_tax_code: Option<String>,
    pub revision: i64,
}

impl ProductRule {
    pub(crate) fn json(&self) -> Value {
        json!({
            "id": self.id,
            "product_id": self.product_id,
            "default_tax_code": self.default_tax_code,
            "revision": self.revision,
        })
    }
}

pub(crate) async fn list_product_rules(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
) -> bilibi_database::Result<Vec<ProductRule>> {
    let rows = c
        .query(
            "SELECT id, product_id, default_tax_code, revision \
             FROM commerce_sales_product_rules \
             WHERE tenant_id=$1 AND company_id=$2 \
             ORDER BY product_id ASC",
            &[&tenant, &company],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| ProductRule {
            id: row.get(0),
            product_id: row.get(1),
            default_tax_code: row.get(2),
            revision: row.get(3),
        })
        .collect())
}

pub(crate) async fn tax_defaults(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    products: &[i64],
) -> bilibi_database::Result<std::collections::HashMap<i64, String>> {
    if products.is_empty() {
        return Ok(Default::default());
    }
    let rows = c.query(
        "SELECT product_id, default_tax_code FROM commerce_sales_product_rules
         WHERE tenant_id=$1 AND company_id=$2 AND product_id=ANY($3) AND default_tax_code IS NOT NULL",
        &[&tenant, &company, &products],
    ).await?;
    Ok(rows.into_iter().map(|r| (r.get(0), r.get(1))).collect())
}

pub(crate) async fn get_product_rule(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    product_id: i64,
) -> bilibi_database::Result<Option<ProductRule>> {
    let row = c
        .query_opt(
            "SELECT id, product_id, default_tax_code, revision \
             FROM commerce_sales_product_rules \
             WHERE tenant_id=$1 AND company_id=$2 AND product_id=$3",
            &[&tenant, &company, &product_id],
        )
        .await?;
    Ok(row.map(|r| ProductRule {
        id: r.get(0),
        product_id: r.get(1),
        default_tax_code: r.get(2),
        revision: r.get(3),
    }))
}

struct ProductRuleList;
impl ReadHandler for ProductRuleList {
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
            crate::authorize(c, s, company, VIEW).await?;
            let rules = list_product_rules(c, s.tenant(), company).await?;
            let items: Vec<Value> = rules.iter().map(ProductRule::json).collect();
            Ok(json!({
                "company_id": company,
                "items": items,
            })
            .into())
        })
    }
}

async fn validate_product_rule(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    v: &Value,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<(i64, Option<ProductRule>, Option<String>)> {
    let product_id = integer(v, "product_id")?;
    let svc = services()?;
    svc.records
        .check(c, s, "product", &product_id.to_string())
        .await?
        .map_err(|e| bilibi_agent_api::invalid("product_id", e.message()))?;
    let existing = get_product_rule(c, s.tenant(), company, product_id).await?;
    let raw_tax = if v.get("default_tax_code").is_some() {
        optional_text(v, "default_tax_code", 50)?
    } else {
        existing.as_ref().and_then(|r| r.default_tax_code.clone())
    };
    let normalized_tax = match tax::code_key(raw_tax.as_deref()) {
        None => None,
        Some(code) => {
            if svc.ports.tax_codes_available() {
                let catalog = if let Some(tx) = tx {
                    svc.ports.tax_codes(tx, s, company).await?
                } else if let Some(sql) = c.transaction() {
                    svc.ports.tax_codes(sql, s, company).await?
                } else {
                    let sql = c.sql_client().await?;
                    svc.ports.tax_codes(sql, s, company).await?
                };
                if let Some(codes) = catalog {
                    let matched = codes
                        .iter()
                        .find(|tc| tc.code.eq_ignore_ascii_case(&code))
                        .ok_or_else(|| {
                            bilibi_agent_api::invalid(
                                "default_tax_code",
                                format!(
                                    "Choose an active tax code for this company (got '{code}')."
                                ),
                            )
                        })?;
                    Some(matched.code.clone())
                } else {
                    Some(code)
                }
            } else {
                Some(code)
            }
        }
    };
    Ok((product_id, existing, normalized_tax))
}

struct ProductRuleSave;
impl WriteHandler for ProductRuleSave {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = integer(v, "company_id")?;
            crate::authorize(c, s, company, MANAGE).await?;
            check_company_writable(c, s, company, false).await?;
            let (product_id, existing, default_tax_code) =
                validate_product_rule(c, s, company, v, None).await?;
            Ok(json!({
                "company_id": company,
                "product_id": product_id,
                "before": existing.as_ref().map(ProductRule::json),
                "default_tax_code": default_tax_code,
            })
            .into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = integer(v, "company_id")?;
            crate::authorize(tx.sql(), s, company, MANAGE).await?;
            check_company_writable(tx.sql(), s, company, true).await?;
            let (product_id, existing, default_tax_code) =
                validate_product_rule(tx.sql(), s, company, v, Some(tx)).await?;
            let tenant = s.tenant();
            let before = existing
                .as_ref()
                .map_or_else(|| json!({}), ProductRule::json);
            let saved = tx
                .mutate(move |sql| {
                    Box::pin(async move {
                        let row = sql
                            .query_one(
                                "INSERT INTO commerce_sales_product_rules \
                                 (tenant_id, company_id, product_id, default_tax_code) \
                                 VALUES ($1, $2, $3, $4) \
                                 ON CONFLICT (tenant_id, company_id, product_id) DO UPDATE \
                                 SET default_tax_code = EXCLUDED.default_tax_code, \
                                     revision = commerce_sales_product_rules.revision + 1 \
                                 RETURNING id, product_id, default_tax_code, revision",
                                &[&tenant, &company, &product_id, &default_tax_code],
                            )
                            .await?;
                        let rule = ProductRule {
                            id: row.get(0),
                            product_id: row.get(1),
                            default_tax_code: row.get(2),
                            revision: row.get(3),
                        };
                        let change = Change {
                            kind: "commerce.sales.product_rule".into(),
                            id: rule.id,
                            old: before,
                            new: rule.json(),
                        };
                        Ok((rule, vec![change]))
                    })
                })
                .await?;
            Ok(saved.json().into())
        })
    }
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "commerce/sales.product_rules",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[
                Operation {
                    key: PRODUCT_RULE_LIST_OP,
                    title: "List product counter rules",
                    summary: "List per-product counter default tax codes for a selling company.",
                    keywords: &["commerce", "sales", "counter", "product", "tax"],
                    capability: VIEW,
                    input: || json!({
                        "type": "object",
                        "required": ["company_id"],
                        "properties": { "company_id": { "type": "integer", "minimum": 1 } }
                    }),
                    output: || json!({ "type": "object" }),
                    handler: Handler::Read(&ProductRuleList),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: PRODUCT_RULE_SAVE_OP,
                    title: "Save product counter rule",
                    summary: "Set the default counter tax code of a product for a selling company.",
                    keywords: &["commerce", "sales", "counter", "product", "tax"],
                    capability: MANAGE,
                    input: || json!({
                        "type": "object",
                        "required": ["company_id", "product_id"],
                        "properties": {
                            "company_id": { "type": "integer", "minimum": 1 },
                            "product_id": { "type": "integer", "minimum": 1 },
                            "default_tax_code": { "type": "string", "maxLength": 50, "nullable": true }
                        }
                    }),
                    output: || json!({ "type": "object" }),
                    handler: Handler::SafeWrite(&ProductRuleSave),
                    channels: Channels::Every,
                    step_up: &[],
                },
            ],
            guides: &[],
        },
    )
}
