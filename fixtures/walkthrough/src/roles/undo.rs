//! Exercise the same company policy through plans and the sales order page.
use super::{refused, trigger_ui_undo};
use crate::{check, margins, write, Held, COMPANY, TENANT};
use bilibi_agent_api::plans::{PlannedOperation, Plans};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(super) const POLICY: &str = "commerce.sales.counter_undo_policy";
pub(super) const MINUTES: &str = "commerce.sales.counter_undo_minutes";
const SET: &str = "base.settings_editor.company.set";
const POST: &str = "commerce.sales.counter_sale.post";
const UNDO: &str = "commerce.sales.counter_sale.undo";

pub(super) async fn set(
    db: &mut Db,
    plans: &Plans,
    admin: &Scope,
    key: &str,
    value: &str,
) -> Result<()> {
    write(
        db,
        plans,
        admin,
        SET,
        json!({"company_id":COMPANY,"key":key,"value":value}),
    )
    .await?;
    Ok(())
}

pub(super) async fn restore(db: &mut Db, plans: &Plans, admin: &Scope, key: &str) -> Result<()> {
    write(
        db,
        plans,
        admin,
        "base.settings_editor.company.restore",
        json!({"company_id":COMPANY,"key":key}),
    )
    .await?;
    Ok(())
}

async fn invalid(
    db: &mut Db,
    plans: &Plans,
    actor: &Scope,
    operation: &str,
    input: Value,
    field: &str,
    risk: &str,
) -> Result<()> {
    let steps = [PlannedOperation {
        key: operation.into(),
        input,
    }];
    let preview = plans
        .preview(db, &Held(actor), &steps)
        .await
        .map_err(|_| Error::Invalid)?;
    let commit = plans.commit(db, actor, &Held(actor), &steps).await;
    let rejected = |r: &Value| r["error"]["fields"][field].is_array();
    check(
        rejected(&preview["results"][0])
            && matches!(commit,
        Err(bilibi_agent_api::Error::PlanRejected(v)) if rejected(&v[0])),
        risk,
    )
}

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    plans: &Plans,
    seller: &Scope,
    manager: &Scope,
    basket: &Value,
    credential: &str,
) -> Result<()> {
    let c = bilibi_walkthrough_fixture::checking().await?;
    // The workplace proof rechecks the seller's live connection in the plan.
    let connection: i64 = c.query_one(
        "INSERT INTO core_agent_connections(tenant_id, user_id, person_id, agent_id, expires_at)
         SELECT tenant_id, id, person_id, 'counter-sale', now() + interval '1 hour'
         FROM users WHERE tenant_id=$1 AND id=$2 RETURNING id",
        &[&TENANT, &seller.user()],
    ).await?.get(0);
    let agent = seller
        .clone()
        .for_agent(connection, None, "counter-sale".into(), None);
    let own = write(db, plans, &agent, POST, basket.clone()).await?;
    let id = own["id"].as_i64().ok_or(Error::Invalid)?;
    invalid(
        db,
        plans,
        seller,
        UNDO,
        json!({"company_id":COMPANY,"id":id,"reason":"  "}),
        "reason",
        "A seller cannot reverse payment without explaining the correction",
    )
    .await?;
    let reason = "Duplicate charge";
    let (_, page) = trigger_ui_undo(db, services, seller, credential, id, reason, None).await?;
    let events = c
        .query(
            "SELECT name, version::bigint, payload FROM base_events WHERE tenant_id=$1
        AND name IN ('commerce/sales.return_received','commerce/sales.counter_sale_undone')
        AND (payload->>'order_id')::bigint=$2 ORDER BY id",
            &[&TENANT, &id],
        )
        .await?;
    check(
        page.contains("/commerce/sales-returns/") && events.len() == 2,
        "The seller undoes their agent's sale on the page and emits both events",
    )?;
    let received: Value = events[0].get(2);
    check(
        events[0].get::<_, String>(0) == "commerce/sales.return_received"
            && events[0].get::<_, i64>(1) == 2
            && received["lines"][0]["quantity"] == "2.5"
            && received["reason"] == "Duplicate charge"
            && events[1].get::<_, String>(0) == "commerce/sales.counter_sale_undone"
            && events[1].get::<_, i64>(1) == 1
            && events[1].get::<_, Value>(2)["total"] == "10.00",
        "Undo returns all stock and preserves the payment reversal total",
    )?;

    let raced = write(db, plans, seller, POST, basket.clone()).await?;
    let id = raced["id"].as_i64().ok_or(Error::Invalid)?;
    let meanwhile = Some((plans, manager));
    let (_, refusal) =
        trigger_ui_undo(db, services, seller, credential, id, reason, meanwhile).await?;
    check(
        refusal.contains("was already undone by sales return")
            && !refusal.contains("Open the sale you meant to undo in Sales orders."),
        "A seller whose undo is refused sees the real reason",
    )?;

    let old = write(db, plans, seller, POST, basket.clone()).await?;
    let id = old["id"].as_i64().ok_or(Error::Invalid)?;
    let other = write(db, plans, manager, POST, basket.clone()).await?;
    let limit = write(
        db,
        plans,
        manager,
        SET,
        json!({"company_id":COMPANY,"key":MINUTES,"value":"1"}),
    )
    .await?;
    check(
        limit["value_before"] == "5" || limit["value_before"] == 5,
        "The default undo window is five minutes",
    )?;
    // History is append-only. Let both sales actually pass the shortest
    // configurable window, without altering the clock or rewriting history.
    db.release();
    tokio::time::sleep(std::time::Duration::from_secs(61)).await;
    let input = json!({"company_id":COMPANY,"id":id,"reason":"Charged twice"});
    invalid(
        db,
        plans,
        seller,
        UNDO,
        input.clone(),
        "id",
        "An older payment needs a supervisor after the configured minute",
    )
    .await?;
    let page = margins::detail(db, services, seller, id).await?;
    check(
        !page.contains("counter-order-undo") && page.contains("time limit has passed"),
        "The order explains why the seller cannot reverse an older payment",
    )?;
    for (key, value) in [(MINUTES, "0"), (POLICY, "unknown")] {
        invalid(
            db,
            plans,
            manager,
            SET,
            json!({"company_id":COMPANY,"key":key,"value":value}),
            "value",
            "An invalid policy cannot change who can reverse payments",
        )
        .await?;
    }
    restore(db, plans, manager, MINUTES).await?;
    let result = write(db, plans, &agent, UNDO, input).await?;
    check(
        result["undone"] == true,
        "A longer company window lets the seller fix the same payment",
    )?;

    let id = other["id"].as_i64().ok_or(Error::Invalid)?;
    let input = json!({"company_id":COMPANY,"id":id,"reason":"Customer paid twice"});
    invalid(
        db,
        plans,
        seller,
        UNDO,
        input.clone(),
        "id",
        "The default protects another seller's payment",
    )
    .await?;
    let page = margins::detail(db, services, seller, id).await?;
    check(
        !page.contains("counter-order-undo") && page.contains("seller who posted"),
        "The order points to the seller or supervisor",
    )?;
    refused(
        db,
        plans,
        seller,
        SET,
        json!({"company_id":COMPANY,"key":POLICY,"value":"any"}),
        "A seller cannot grant themselves wider payment reversal rights",
    )
    .await?;
    set(db, plans, manager, POLICY, "any").await?;
    set(db, plans, manager, MINUTES, "1").await?;
    invalid(
        db,
        plans,
        seller,
        UNDO,
        json!({"company_id":COMPANY,"id":id}),
        "reason",
        "Any seller still needs a reason to reverse a payment",
    )
    .await?;
    refused(
        db,
        plans,
        seller,
        "commerce.sales.return.create",
        json!({"company_id":COMPANY,"order_id":id}),
        "Any seller grants no separate stock returns",
    )
    .await?;
    let result = write(db, plans, seller, UNDO, input).await?;
    check(
        result["return"]["record"]["status"] == "received",
        "Any seller permits a full reversal of another seller's older sale",
    )?;

    let fresh = write(db, plans, seller, POST, basket.clone()).await?;
    set(db, plans, manager, POLICY, "supervisors").await?;
    let input = json!({"company_id":COMPANY,"id":fresh["id"],"reason":"Duplicate charge"});
    invalid(
        db,
        plans,
        seller,
        UNDO,
        input.clone(),
        "id",
        "Supervisors only protects even the seller's latest payment",
    )
    .await?;
    let result = write(db, plans, manager, UNDO, input).await?;
    check(
        result["undone"] == true,
        "A supervisor reverses another person's payment",
    )?;
    restore(db, plans, manager, POLICY).await
}
