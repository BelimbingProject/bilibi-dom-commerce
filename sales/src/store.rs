use crate::Record;
use bilibi_agent_api::OperationClient;
use bilibi_database::{Change, MutationTransaction, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use tokio_postgres::Row;

/// Search predicate (`$5` is the escaped pattern) shared by `list` and `count` so a page and its total never disagree.
/// The structured `external_reference` column matches on its own, so an order loaded from another system is found by that reference
/// even when no `facts.reference` was composed.
/// `facts.order_number` is the sales order number on a delivery or a return, so that list finds the order the person is holding.
/// Both `number` and `facts.order_number` also match with a leading `#` (using `NULLIF` so a missing or empty `order_number` never matches `#`).
const SEARCH: &str = "(number::text ILIKE $5 OR ('#' || number::text) ILIKE $5 OR facts->>'customer_code' ILIKE $5 OR facts->>'customer_name' ILIKE $5 OR facts->>'contact_name' ILIKE $5 OR facts->>'reference' ILIKE $5 OR facts->>'packing_number' ILIKE $5 OR facts->>'order_number' ILIKE $5 OR ('#' || NULLIF(facts->>'order_number', '')) ILIKE $5 OR external_reference ILIKE $5)";
const COLS: &str = "id,revision,number::text,status,facts,shipping,custom_fields,external_source,external_reference,external_on::text,undone_return_id,(SELECT r.number::text FROM commerce_sales_documents r WHERE r.tenant_id=commerce_sales_documents.tenant_id AND r.company_id=commerce_sales_documents.company_id AND r.id=commerce_sales_documents.undone_return_id)";

fn row(r: &Row, kind: &str, company: i64) -> Result<Record> {
    if company < 1 {
        return Err(bilibi_database::Error::NotFound);
    }
    Ok(Record {
        id: r.try_get(0)?,
        revision: r.try_get(1)?,
        company_id: company,
        code: r.try_get(2)?,
        status: r.try_get(3)?,
        facts: r.try_get(4)?,
        shipping: r.try_get(5)?,
        custom_fields: r.try_get(6)?,
        external_source: r.try_get(7)?,
        external_reference: r.try_get(8)?,
        external_on: r.try_get(9)?,
        undone_return_id: r.try_get(10)?,
        undone_return_number: r.try_get(11)?,
        kind: kind.into(),
    })
}
pub(crate) async fn get(
    c: &dyn OperationClient,
    t: i64,
    co: i64,
    k: &str,
    id: i64,
) -> Result<Option<Record>> {
    if co < 1 {
        return Err(bilibi_database::Error::NotFound);
    }
    let sql = format!(
        "SELECT {COLS} FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind=$4"
    );
    let r = c.query_opt(&sql, &[&t, &co, &id, &k]).await?;
    r.as_ref().map(|r| row(r, k, co)).transpose()
}
pub(crate) async fn get_by_number(
    c: &dyn OperationClient,
    t: i64,
    co: i64,
    k: &str,
    number: i64,
) -> Result<Option<Record>> {
    if co < 1 || number < 1 {
        return Err(bilibi_database::Error::NotFound);
    }
    let sql = format!(
        "SELECT {COLS} FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind=$3 AND number=$4"
    );
    let r = c.query_opt(&sql, &[&t, &co, &k, &number]).await?;
    r.as_ref().map(|r| row(r, k, co)).transpose()
}
// Apply delivery filters before pagination. A draft or shipped delivery reserves
// stock but leaves the line open until it is delivered. Match each line separately.
fn status_filter(kind: &str, status: &str) -> &'static str {
    if kind == "order" && matches!(status, "to_deliver" | "delivered") {
        return "status='confirmed' AND undone_return_id IS NULL
          AND ($4::text='to_deliver') = EXISTS (
            SELECT 1 FROM jsonb_array_elements(commerce_sales_documents.facts->'lines') ordered
            LEFT JOIN (
              SELECT (item->>'order_line_number')::bigint AS line_number,
                     sum((item->>'quantity')::numeric) AS delivered
              FROM commerce_sales_documents d, jsonb_array_elements(d.facts->'lines') item
              WHERE d.tenant_id=commerce_sales_documents.tenant_id
                AND d.company_id=commerce_sales_documents.company_id
                AND d.kind='delivery' AND d.status IN ('delivered','finished')
                AND (d.facts->>'order_id')::bigint=commerce_sales_documents.id
              GROUP BY 1
            ) quantities ON quantities.line_number=(ordered->>'line_number')::bigint
            WHERE (ordered->>'quantity')::numeric > COALESCE(quantities.delivered,0)
          )";
    }
    "($4='' OR status=$4)"
}

pub(crate) async fn list(
    c: &dyn OperationClient,
    t: i64,
    companies: &[i64],
    k: &str,
    q: &str,
    status: &str,
    limit: i64,
    offset: i64,
) -> Result<Vec<Record>> {
    if companies.is_empty() {
        return Ok(Vec::new());
    }
    if companies.iter().any(|company| *company < 1) {
        return Err(bilibi_database::Error::NotFound);
    }
    let filter = status_filter(k, status);
    let query = format!("%{}%", q.replace('%', "\\%").replace('_', "\\_"));
    let sql = format!(
        "SELECT {COLS},company_id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id = ANY($2) AND company_id > 0 AND kind=$3 AND {filter} AND {SEARCH} ORDER BY id DESC LIMIT $6 OFFSET $7"
    );
    let rows = c
        .query(
            &sql,
            &[&t, &companies, &k, &status, &query, &limit, &offset],
        )
        .await?;
    rows.iter()
        .map(|r| {
            let company: i64 = r.try_get(12)?;
            row(r, k, company)
        })
        .collect()
}
pub(crate) async fn history(
    c: &dyn OperationClient,
    t: i64,
    co: i64,
    id: i64,
) -> Result<Vec<Value>> {
    c.query("SELECT id,from_status,to_status,user_id,impersonator_id,reason,recorded_at FROM commerce_sales_history WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 ORDER BY id",&[&t,&co,&id]).await?.iter().map(|r|Ok(json!({"id":r.try_get::<_,i64>(0)?,"from":r.try_get::<_,Option<String>>(1)?,"to":r.try_get::<_,String>(2)?,"user_id":r.try_get::<_,i64>(3)?,"impersonator_id":r.try_get::<_,Option<i64>>(4)?,"reason":r.try_get::<_,String>(5)?,"at":jiff::Timestamp::try_from(r.try_get::<_,std::time::SystemTime>(6)?).map_err(|_|bilibi_database::Error::Internal)?.to_string()}))).collect()
}

pub(crate) async fn apply(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    co: i64,
    kind: &str,
    old: Option<Record>,
    facts: Value,
    shipping: Value,
    custom_fields: Value,
    target: &str,
    reason: &str,
    quotation: Option<i64>,
    external: Option<crate::external::Mark>,
) -> Result<Record> {
    if co < 1 {
        return Err(bilibi_database::Error::NotFound);
    }
    let t = scope.tenant();
    let user = scope.user();
    let impersonator = scope.impersonator().map(|operator| operator.user());
    let kind = kind.to_owned();
    let target = target.to_owned();
    let reason = reason.to_owned();
    tx.mutate(move |sql|Box::pin(async move {
        let r = if let Some(before) = &old {
            if before.status == "draft" && target == "draft" {
                let q = format!(
                    "UPDATE commerce_sales_documents SET facts=$4,shipping=$5,custom_fields=$6,revision=revision+1 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {COLS}"
                );
                sql.query_one(&q, &[&t, &co, &before.id, &facts, &shipping, &custom_fields]).await?
            } else if before.kind == "order" && matches!(before.status.as_str(), "draft" | "confirmed") && target == before.status && shipping != before.shipping {
                let q = format!(
                    "UPDATE commerce_sales_documents SET shipping=$4,revision=revision+1 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {COLS}"
                );
                sql.query_one(&q, &[&t, &co, &before.id, &shipping]).await?
            } else {
                let q = format!(
                    "UPDATE commerce_sales_documents SET status=$4,revision=revision+1 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 RETURNING {COLS}"
                );
                sql.query_one(&q, &[&t, &co, &before.id, &target]).await?
            }
        } else {
            let (source, reference, on) = match external {
                Some(mark) => (Some(mark.source), Some(mark.reference), Some(mark.on)),
                None => (None, None, None),
            };
            let q = format!(
                "INSERT INTO commerce_sales_documents(tenant_id,company_id,kind,number,status,quotation_id,facts,shipping,custom_fields,external_source,external_reference,external_on) SELECT $1,$2,$3,COALESCE(MAX(number),0)+1,$4,$5,$6,$7,$8,$9,$10,CAST(NULLIF($11::text, '') AS date) FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind=$3 RETURNING {COLS}"
            );
            sql.query_one(&q, &[&t, &co, &kind, &target, &quotation, &facts, &shipping, &custom_fields, &source, &reference, &on]).await?
        };
        let saved = row(&r, &kind, co)?;
        let mut changes = vec![Change{
            kind: format!("commerce.sales.{kind}"),
            id: saved.id,
            old: old.as_ref().map_or(json!({}), Record::snapshot),
            new: saved.snapshot(),
        }];
        let record_history = old.as_ref().is_none_or(|before| before.status != target);
        if record_history {
            let from = old.as_ref().map(|r| r.status.clone());
            let h = sql.query_one(
                "INSERT INTO commerce_sales_history(tenant_id,company_id,document_id,from_status,to_status,user_id,impersonator_id,reason) VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
                &[&t, &co, &saved.id, &from, &target, &user, &impersonator, &reason],
            ).await?;
            changes.push(Change{
                kind: "commerce.sales.history".into(),
                id: h.try_get(0)?,
                old: json!({}),
                new: json!({
                    "document_id": saved.id,
                    "from_status": from,
                    "to_status": target,
                    "user_id": user,
                    "impersonator_id": impersonator,
                    "reason": reason
                }),
            });
        }
        Ok((saved, changes))
    })).await
}
pub(crate) async fn count(
    c: &dyn OperationClient,
    t: i64,
    companies: &[i64],
    k: &str,
    q: &str,
    status: &str,
) -> Result<i64> {
    if companies.is_empty() {
        return Ok(0);
    }
    if companies.iter().any(|company| *company < 1) {
        return Err(bilibi_database::Error::NotFound);
    }
    let filter = status_filter(k, status);
    let query = format!("%{}%", q.replace('%', "\\%").replace('_', "\\_"));
    let sql = format!("SELECT COUNT(*) FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id = ANY($2) AND company_id > 0 AND kind=$3 AND {filter} AND {SEARCH}");
    let row = c
        .query_opt(&sql, &[&t, &companies, &k, &status, &query])
        .await?;
    Ok(row.ok_or(bilibi_database::Error::Internal)?.try_get(0)?)
}
