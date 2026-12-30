//! A packing list shipped in two lots stays a single dispatch on that order
//! line. The second draft reserves the rest but has not left the warehouse.
use crate::{check, COMPANY, TENANT};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_ports::{PortError, Ports};
use bilibi_tenancy::{Authentication, Scope};
use serde_json::{json, Value};

pub(super) async fn verify(
    db: &Db,
    services: &Services,
    manager: &Scope,
    order: i64,
    packing: i64,
) -> Result<()> {
    let port = "commerce/sales.shipped_lines";
    let ports = services.get::<Ports>(bilibi_ports::SERVICE)?;
    let client = &**db.get().await?;
    let line = json!({"order_id":order,"line_number":1});
    let input = json!({"company_id":COMPANY,"lines":[line,line]});
    let viewer = services
        .get::<Authentication>("base/tenancy.authentication")?
        .authenticate(client, TENANT, 7, "walkthrough".into())
        .await?;
    for (scope, company) in [(&viewer, COMPANY), (manager, 2)] {
        let mut request = input.clone();
        request["company_id"] = json!(company);
        let result = ports.call::<_, Value>(client, scope, port, &request).await;
        check(
            matches!(result, Err(PortError::Refused(Error::Forbidden))),
            "a shipment read requires picking access in the requested company",
        )?;
    }
    let result = ports
        .call::<_, Value>(client, manager, port, &input)
        .await
        .map_err(|e| {
            eprintln!("shipment read: {e:?}");
            Error::Invalid
        })?;
    let qty = result[0]["quantity"].as_str().ok_or(Error::Invalid)?;
    check(
        result
            == json!([{"order_id":order,"line_number":1,"quantity":qty,"packing_list_id":packing}])
            && qty.parse::<rust_decimal::Decimal>().ok() == Some(5.into()),
        "only the requested shipped quantity and packing link, once, with no sales details",
    )
}
