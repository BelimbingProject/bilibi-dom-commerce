//! Stock already dispatched for specific order lines, on the caller's connection.
//! This read never grants access to sales documents.
use crate::MODULE;
use bilibi_database::{Error, Result};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_ports::{on_client, request, Port, PortClient, PortFuture, PortProvider, PORTS};
use bilibi_tenancy::Scope;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio_postgres::GenericClient;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    company_id: i64,
    lines: Vec<Line>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Line {
    order_id: i64,
    line_number: i32,
}

struct Shipments;

impl PortProvider for Shipments {
    fn call<'a>(&'a self, client: PortClient<'a>, scope: &'a Scope, body: Value) -> PortFuture<'a> {
        Box::pin(async move {
            let query: Request = request(body)?;
            on_client!(client, |c| read(c, scope, query).await)
        })
    }
}

async fn read(c: &(impl GenericClient + Sync), scope: &Scope, query: Request) -> Result<Value> {
    let company = query.company_id;
    if company <= 0
        || !(1..=2000).contains(&query.lines.len())
        || query
            .lines
            .iter()
            .any(|l| l.order_id <= 0 || l.line_number <= 0)
    {
        return Err(Error::Invalid);
    }
    // Recheck the same picking authority on this company even for a direct
    // port call. The caller cannot nominate a capability or another actor.
    let mut allowed = false;
    for key in [
        "supply-chain.warehouse.view",
        "supply-chain.warehouse.picking.manage",
        "supply-chain.warehouse.picking.pick",
    ] {
        match bilibi_company::authorize_work_target(c, scope, company, key).await {
            Ok(_) => {
                allowed = true;
                break;
            }
            Err(Error::Forbidden) => (),
            Err(error) => return Err(error),
        }
    }
    if !allowed {
        return Err(Error::Forbidden);
    }
    // One packing list can span several deliveries. A manual shipment has
    // no packing list and therefore covers no identified warehouse pick.
    let rows = c
        .query(
            "WITH wanted AS (
            SELECT DISTINCT order_id,line_number
            FROM jsonb_to_recordset($3) AS w(order_id bigint,line_number integer)
         )
         SELECT w.order_id,w.line_number,(d.facts->>'packing_list_id')::bigint,
                sum((item->>'quantity')::numeric)::text
         FROM commerce_sales_documents d
         CROSS JOIN LATERAL jsonb_array_elements(d.facts->'lines') item
         JOIN wanted w ON w.order_id=(d.facts->>'order_id')::bigint
            AND w.line_number=(item->>'order_line_number')::integer
         WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.kind='delivery'
           AND d.status IN ('shipped','delivered','finished')
           AND (d.facts->>'order_id')::bigint IN (SELECT order_id FROM wanted)
         GROUP BY 1,2,3",
            &[&scope.tenant(), &company, &json!(query.lines)],
        )
        .await?;
    let mut shipments = Vec::with_capacity(rows.len());
    for row in rows {
        shipments.push(json!({
            "order_id": row.try_get::<_,i64>(0)?,
            "line_number": row.try_get::<_,i32>(1)?,
            "packing_list_id": row.try_get::<_,Option<i64>>(2)?,
            "quantity": row.try_get::<_,String>(3)?,
        }));
    }
    Ok(Value::Array(shipments))
}

inventory::submit! {
    Contribution::new(PORTS, "commerce/sales.shipped_lines",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Port { provider: &Shipments })
}
