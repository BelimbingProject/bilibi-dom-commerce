//! End-to-end walkthrough for Commerce `supply_chain/warehouse.packing_completed` v1 intake,
//! the quotation and sales order write ports, and the document read operations.
//! Run against a fresh disposable database:
//! `BILIBI_ENV=development DATABASE_URL=postgres://... cargo run -p bilibi-commerce-walkthrough`
use bilibi_agent_api::plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans};
use bilibi_authz::{
    grants::Grants,
    roles::{Query as RoleQuery, Sort as RoleSort},
    SystemScope,
};
use bilibi_base::queue::{Config, Executor, Queue};
use bilibi_commerce_sales::{Sales, SERVICE as SALES_SERVICE};
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use serde_json::{json, Value};
use std::{sync::Arc, time::Duration};
use tokio_postgres::Transaction;

mod chaining;
mod contracts;
mod counter_sale;
mod delivery_lots;
mod duplicate;
mod external_source;
mod history;
mod line_patch;
mod margins;
mod order_port;
mod price_follow;
mod quotation_mail_security;
mod quotation_port;
mod quotation_print_email;
mod reads;
mod roles;
mod shipped_lines;
mod unit_price;
mod worksheet_grid;

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();

const TENANT: i64 = 1;
const COMPANY: i64 = 1;
const MANAGER: i64 = 1;
const ADMIN: i64 = 4;
const CORE_ADMIN: i64 = 6;

struct Held<'a>(&'a Scope);
impl PlanAuthority for Held<'_> {
    fn verify<'a>(&'a self, _: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.0.clone(),
                credential_binding: "commerce-packing-walkthrough".into(),
            })
        })
    }
}

fn check(ok: bool, msg: &str) -> Result<()> {
    if !ok {
        eprintln!("FAIL: {msg}");
        return Err(Error::Invalid);
    }
    println!("ok: {msg}");
    Ok(())
}

async fn write(
    db: &mut Db,
    plans: &Plans,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<Value> {
    plans
        .commit(
            db,
            scope,
            &Held(scope),
            &[PlannedOperation {
                key: key.into(),
                input,
            }],
        )
        .await
        .map(|result| result["results"][0]["result"]["result"].clone())
        .map_err(|error| {
            eprintln!("operation {key} failed: {error:?}");
            Error::Invalid
        })
}

async fn run_until<T>(
    pool: &bilibi_database_pool::Pool,
    services: &Services,
    ready: impl std::future::Future<Output = Result<T>>,
) -> Result<T> {
    let executor = Executor::from_services(
        services,
        pool,
        Config {
            concurrency: 2,
            poll_interval: Duration::from_millis(50),
            lease_seconds: 30,
            max_runtime: Duration::from_secs(60),
        },
    )?;
    let (stop, shutdown) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(async move { executor.run(shutdown).await });
    let result = ready.await;
    let _ = stop.send(true);
    let stopped = worker.await.map_err(|_| Error::Internal)?;
    let value = result?;
    stopped?;
    Ok(value)
}

async fn wait_for_intake(
    checking: &bilibi_walkthrough_fixture::Checking,
    packing_list_id: i64,
    expected_status: &str,
) -> Result<Option<i64>> {
    for _ in 0..200 {
        let row = checking
            .query_opt(
                "SELECT status, delivery_id FROM commerce_sales_packing_intakes \
                 WHERE tenant_id=$1 AND company_id=$2 AND packing_list_id=$3",
                &[&TENANT, &COMPANY, &packing_list_id],
            )
            .await?;
        if let Some(row) = row {
            let status: String = row.get(0);
            let delivery_id: Option<i64> = row.get(1);
            if status == expected_status {
                return Ok(delivery_id);
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    check(
        false,
        &format!("timed out waiting for packing_list {packing_list_id} -> {expected_status}"),
    )?;
    Ok(None)
}

async fn enqueue_synthetic_packing_event(
    db: &mut Db,
    boundary: &MutationBoundary,
    queue: &Queue,
    checking: &bilibi_walkthrough_fixture::Checking,
    packing_list_id: i64,
    part_index: i32,
    payload: Value,
) -> Result<()> {
    let key = format!("packing_list:{packing_list_id}:line:{part_index}");
    let subject = format!("packing_list:{packing_list_id}");
    let event_id: i64 = checking
        .query_one(
            "INSERT INTO base_events(tenant_id,publisher,name,version,subject,event_key,payload,trace_id) \
             VALUES($1,'supply_chain/warehouse','supply_chain/warehouse.packing_completed',1,$2,$3,$4,'walkthrough') \
             RETURNING id",
            &[&TENANT, &subject, &key, &payload],
        )
        .await?
        .get(0);
    checking
        .execute(
            "INSERT INTO base_events_deliveries(event_id,subscriber) VALUES($1,'commerce/sales.packing_completed')",
            &[&event_id],
        )
        .await?;
    let client = db.get_mut().await?;
    let sys_scope = SystemScope::rehydrate(&**client, TENANT, Some("domain-events")).await?;
    let mut tx = boundary
        .begin(
            client,
            sys_scope.mutation_context("walkthrough.enqueue_packing_event"),
        )
        .await?;
    queue
        .enqueue_system(
            &mut tx,
            &sys_scope,
            "base/events-delivery",
            json!({ "event_id": event_id }),
        )
        .await?;
    tx.commit().await?;
    db.release();
    Ok(())
}

async fn grant_tenant_owner_to_manager(grants: &Grants, db: &mut Db, admin: &Scope) -> Result<()> {
    let roles = {
        let client = db.get().await?;
        bilibi_authz::roles::list(
            &**client,
            admin,
            &[],
            &RoleQuery {
                search: String::new(),
                sort: RoleSort::Name,
                descending: false,
                page: 1,
                page_size: 100,
            },
        )
        .await?
    };
    db.release();
    let owner_role = roles
        .entries
        .iter()
        .find(|r| r.code.as_deref() == Some("tenant_owner"))
        .ok_or(Error::NotFound)?
        .id;
    grants
        .assign_role(db, admin, MANAGER, owner_role, true)
        .await?;
    Ok(())
}

async fn give_admin_desk(db: &mut Db, services: &Services, auth: &Authentication) -> Result<Scope> {
    let admin = {
        let client = db.get().await?;
        auth.authenticate(&**client, TENANT, ADMIN, "walkthrough".into())
            .await?
    };
    let operator = {
        let client = db.get().await?;
        auth.authenticate(&**client, TENANT, CORE_ADMIN, "walkthrough".into())
            .await?
    };
    db.release();
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    if admin.current_company().is_none() {
        users.set_desk(db, &operator, COMPANY, ADMIN, true).await?;
    }
    let client = db.get().await?;
    let refreshed = auth
        .authenticate(&**client, TENANT, ADMIN, "walkthrough".into())
        .await?;
    db.release();
    Ok(refreshed)
}

async fn create_confirmed_order(
    db: &mut Db,
    plans: &Plans,
    manager: &Scope,
    reference: &str,
) -> Result<(i64, String)> {
    let created = write(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "reference": reference,
            "lines": [
                {
                    "description": "Packed Widget Alpha",
                    "quantity": "10",
                    "unit": "pcs",
                    "unit_price": "25.00",
                    "tax_code": "ZERO",
                    "tax_rate": "0"
                },
                {
                    "description": "Packed Gasket Beta",
                    "quantity": "5",
                    "unit": "box",
                    "unit_price": "40.00",
                    "tax_code": "ZERO",
                    "tax_rate": "0"
                }
            ]
        }),
    )
    .await?;
    let order_id = created["id"].as_i64().ok_or(Error::Invalid)?;
    let order_number = created["record"]["code"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    write(
        db,
        plans,
        manager,
        "commerce.sales.order.transition",
        json!({
            "company_id": COMPANY,
            "id": order_id,
            "revision": 1,
            "status": "confirmed"
        }),
    )
    .await?;
    Ok((order_id, order_number))
}

pub async fn run(url: &str) -> Result<()> {
    run_scenarios(url, false).await
}

pub async fn run_scenarios(url: &str, counter_only: bool) -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();

    let pool = bilibi_database_pool::pool(url)?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_web::verify_composition(db).await?;
    bilibi_database::migrate(db, &modules).await?;
    bilibi_walkthrough_fixture::install(db).await?;
    bilibi_walkthrough_fixture::set_instance_role(db, "development").await?;

    let mut services = Services::default();
    services.provide("bootstrap.independent", Arc::new(pool.independent()))?;
    services.provide("bootstrap.background", Arc::new(pool.background()))?;
    services.provide(
        bilibi_database::NOTIFICATIONS,
        Arc::new(pool.notifications()),
    )?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    bilibi_database::seeds::run(db, &modules, services.catalog()?, &services).await?;
    if std::env::var("BILIBI_ENV").as_deref() == Ok("development") {
        services
            .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
            .set_enforced(false);
    }

    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let queue = services.get::<Queue>(bilibi_base::queue::SERVICE)?;
    let sales = services.get::<Sales>(SALES_SERVICE)?;
    let checking = bilibi_walkthrough_fixture::checking().await?;

    let admin = give_admin_desk(db, &services, &auth).await?;
    let has_supply_chain = modules.iter().any(|m| m.id == "supply_chain/warehouse");
    grant_tenant_owner_to_manager(&grants, db, &admin).await?;
    let manager = {
        let client = db.get().await?;
        auth.authenticate(&**client, TENANT, MANAGER, "walkthrough".into())
            .await?
    };
    db.release();

    grants
        .set_system(
            db,
            &admin,
            "domain-events",
            "events.delivery.deliver",
            Some(true),
        )
        .await?;
    grants
        .set_system(
            db,
            &admin,
            "commerce-sales",
            "commerce.sales.manage",
            Some(true),
        )
        .await?;

    if counter_only {
        return counter_sale::run(db, &services, &plans, &checking, &manager, &grants, &admin)
            .await;
    }

    let (order_id, order_number) =
        create_confirmed_order(db, &plans, &manager, "PO-PACK-01").await?;
    check(
        order_id > 0,
        &format!("confirmed sales order SO-{order_number} (id {order_id})"),
    )?;

    // Human caller cannot pass packing_list_id directly.
    let manual_refusal = plans
        .commit(
            db,
            &manager,
            &Held(&manager),
            &[PlannedOperation {
                key: "commerce.sales.delivery.create".into(),
                input: json!({
                    "company_id": COMPANY,
                    "order_id": order_id,
                    "packing_list_id": 999,
                    "packing_number": "999",
                    "lines": [{"order_line_number": 1, "quantity": "1"}]
                }),
            }],
        )
        .await;
    check(
        manual_refusal.is_err(),
        "manual delivery.create refuses human-supplied packing_list_id",
    )?;

    // The former packing limit collapsed these two distinct warehouse lots.
    let prefix = "L".repeat(120);
    let lot_a = format!("{prefix}X");
    let lot_b = format!("{prefix}Y");
    let lot_c = "界".repeat(255);
    let (delivery_id_1, packing_id_1, expected_packing_number_1) = if has_supply_chain {
        println!("mode: COMPOSED (Supply Chain + Commerce)");
        run_until(&pool, &services, async {
            for _ in 0..200 {
                let row = checking
                    .query_opt(
                        "SELECT parts_received, part_count FROM supply_chain_warehouse_sales_orders \
                         WHERE tenant_id=$1 AND company_id=$2 AND sales_order_id=$3",
                        &[&TENANT, &COMPANY, &order_id],
                    )
                    .await?;
                if let Some(r) = row {
                    if r.get::<_, i32>(0) == r.get::<_, i32>(1) {
                        return Ok(());
                    }
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            check(false, "timed out waiting for supply_chain_warehouse_sales_orders")
        })
        .await?;

        let pkl = write(
            db,
            &plans,
            &manager,
            "supply_chain.warehouse.picking_list.create",
            json!({
                "company_id": COMPANY,
                "warehouse_location_code": "MAIN-WH",
                "sales_order_id": order_id,
                "reference": "PICK-SO-01",
                "lines": []
            }),
        )
        .await?;
        let pkl_id = pkl["record"]["id"].as_i64().ok_or(Error::Invalid)?;
        let pkl_lines = pkl["record"]["lines"].as_array().ok_or(Error::Invalid)?;
        let line1_id = pkl_lines[0]["id"].as_i64().ok_or(Error::Invalid)?;
        let line2_id = pkl_lines[1]["id"].as_i64().ok_or(Error::Invalid)?;
        let rev = pkl["record"]["revision"].as_i64().ok_or(Error::Invalid)?;

        let picked = write(
            db,
            &plans,
            &manager,
            "supply_chain.warehouse.picking_list.pick",
            json!({
                "company_id": COMPANY,
                "id": pkl_id,
                "expected_revision": rev,
                "allocations": [
                    {"picking_list_line_id": line1_id, "lot_code": lot_a, "quantity": "3"},
                    {"picking_list_line_id": line1_id, "lot_code": lot_b, "quantity": "2"},
                    {"picking_list_line_id": line2_id, "lot_code": lot_c, "quantity": "4"}
                ]
            }),
        )
        .await?;
        let allocs = picked["record"]["allocations"]
            .as_array()
            .ok_or(Error::Invalid)?;
        let find_alloc = |lot: &str| {
            allocs
                .iter()
                .find(|a| a["lot_code"].as_str() == Some(lot))
                .and_then(|a| a["id"].as_i64())
                .ok_or(Error::Invalid)
        };
        let a1 = find_alloc(&lot_a)?;
        let a2 = find_alloc(&lot_b)?;
        let a3 = find_alloc(&lot_c)?;

        let pkg = write(
            db,
            &plans,
            &manager,
            "supply_chain.warehouse.packing_list.create",
            json!({
                "company_id": COMPANY,
                "picking_list_id": pkl_id,
                "ship_to": "Lot 14, Klang Port",
                "reference": "PACK-WAVE-1",
                "packages": [
                    {
                        "package_type": "Carton",
                        "gross_weight": "12.5",
                        "weight_unit": "kg",
                        "lines": [
                            {"picking_allocation_id": a1, "quantity": "3"},
                            {"picking_allocation_id": a3, "quantity": "4"}
                        ]
                    },
                    {
                        "package_type": "Carton",
                        "gross_weight": "5.0",
                        "weight_unit": "kg",
                        "lines": [
                            {"picking_allocation_id": a2, "quantity": "2"}
                        ]
                    }
                ]
            }),
        )
        .await?;
        let pkg_id = pkg["record"]["id"].as_i64().ok_or(Error::Invalid)?;
        let pkg_num = pkg["record"]["packing_number"]
            .as_i64()
            .ok_or(Error::Invalid)?
            .to_string();
        let pkg_rev = pkg["record"]["revision"].as_i64().ok_or(Error::Invalid)?;

        write(
            db,
            &plans,
            &manager,
            "supply_chain.warehouse.packing_list.complete",
            json!({
                "company_id": COMPANY,
                "id": pkg_id,
                "expected_revision": pkg_rev
            }),
        )
        .await?;

        let delivery_id = run_until(&pool, &services, async {
            wait_for_intake(&checking, pkg_id, "created").await
        })
        .await?
        .ok_or(Error::Invalid)?;
        (delivery_id, pkg_id, pkg_num)
    } else {
        println!("mode: STANDALONE COMMERCE (Supply Chain unmounted)");
        let pkg_id = 101_i64;
        let base_payload = |part_index: i32, pkg_num: i32, line_no: i32, lot: &str, qty: &str| {
            json!({
                "company_id": COMPANY,
                "packing_list_id": pkg_id,
                "packing_number": pkg_id,
                "picking_list_id": 11,
                "picking_number": 11,
                "warehouse_location_code": "MAIN-WH",
                "sales_order_id": order_id,
                "sales_order_number": order_number,
                "customer_kind": "company",
                "customer_id": 2,
                "customer_code": "company_002",
                "ship_to": "Lot 14, Klang Port",
                "reference": "PACK-WAVE-1",
                "notes": "",
                "packed_at": "2026-12-07T02:00:00.000000Z",
                "package_count": 2,
                "part_index": part_index,
                "part_count": 3,
                "package": {
                    "id": pkg_num,
                    "package_number": pkg_num,
                    "package_type": "Carton"
                },
                "line": {
                    "id": part_index,
                    "line_number": part_index,
                    "picking_list_line_id": line_no,
                    "picking_allocation_id": part_index,
                    "source_order_line_number": line_no,
                    "product_id": null,
                    "item_ref": "ITEM",
                    "description": "Packed item",
                    "unit": "pcs",
                    "lot_code": lot,
                    "quantity": qty
                }
            })
        };
        enqueue_synthetic_packing_event(
            db,
            &boundary,
            &queue,
            &checking,
            pkg_id,
            1,
            base_payload(1, 1, 1, &lot_a, "3"),
        )
        .await?;
        enqueue_synthetic_packing_event(
            db,
            &boundary,
            &queue,
            &checking,
            pkg_id,
            2,
            base_payload(2, 2, 1, &lot_b, "2"),
        )
        .await?;
        enqueue_synthetic_packing_event(
            db,
            &boundary,
            &queue,
            &checking,
            pkg_id,
            3,
            base_payload(3, 1, 2, &lot_c, "4"),
        )
        .await?;

        let delivery_id = run_until(&pool, &services, async {
            wait_for_intake(&checking, pkg_id, "created").await
        })
        .await?
        .ok_or(Error::Invalid)?;
        (delivery_id, pkg_id, pkg_id.to_string())
    };

    let dlv = sales
        .get(db, &manager, COMPANY, "delivery", delivery_id_1)
        .await?;
    check(
        dlv.status == "draft",
        "auto-created delivery starts as draft",
    )?;
    check(
        dlv.facts["packing_list_id"].as_i64() == Some(packing_id_1)
            && dlv.facts["packing_number"].as_str() == Some(expected_packing_number_1.as_str()),
        "delivery records source packing_list_id and packing_number",
    )?;
    check(
        dlv.facts["ship_to"].as_str() == Some("Lot 14, Klang Port")
            && dlv.facts["reference"].as_str() == Some("PACK-WAVE-1"),
        "delivery carries ship_to and reference from packing list",
    )?;
    let dlv_lines = dlv.facts["lines"].as_array().ok_or(Error::Invalid)?;
    check(
        dlv_lines.len() == 2
            && dlv_lines[0]["order_line_number"].as_i64() == Some(1)
            && dlv_lines[0]["quantity"].as_str() == Some("5")
            && dlv_lines[0]["lots"]
                == json!([
                    {"lot_code": lot_a, "quantity": "3"},
                    {"lot_code": lot_b, "quantity": "2"}
                ])
            && dlv_lines[0].get("lot_code").is_none()
            && dlv_lines[1]["order_line_number"].as_i64() == Some(2)
            && dlv_lines[1]["quantity"].as_str() == Some("4")
            && dlv_lines[1]["lots"] == json!([{"lot_code": lot_c, "quantity": "4"}])
            && dlv_lines[1]["lot_code"].as_str() == Some(lot_c.as_str()),
        "multi-lot/multi-package lines aggregate and preserve packed lot allocations per order line",
    )?;
    let hist = sales.history(db, &manager, COMPANY, delivery_id_1).await?;
    check(
        hist.len() == 1
            && hist[0]["to"].as_str() == Some("draft")
            && hist[0]["user_id"].as_i64() == Some(0),
        "delivery history attributes auto-create to System (user_id 0)",
    )?;

    let dlv_count_before: i64 = checking
        .query_one(
            "SELECT count(*) FROM commerce_sales_documents \
             WHERE tenant_id=$1 AND company_id=$2 AND kind='delivery' AND (facts->>'order_id')::bigint=$3",
            &[&TENANT, &COMPANY, &order_id],
        )
        .await?
        .get(0);
    check(
        dlv_count_before == 1,
        "exactly 1 draft delivery exists for packing list 1",
    )?;

    // Open-quantity bounding: packing 8 on line 1 (only 5 open) and 3 on line 2 (only 1 open).
    enqueue_synthetic_packing_event(
        db,
        &boundary,
        &queue,
        &checking,
        102,
        1,
        json!({
            "company_id": COMPANY, "packing_list_id": 102, "packing_number": 102,
            "sales_order_id": order_id, "sales_order_number": order_number,
            "part_index": 1, "part_count": 2,
            "package": {"id": 1, "package_number": 1, "package_type": "Box"},
            "line": {"id": 1, "line_number": 1, "source_order_line_number": 1, "quantity": "8"}
        }),
    )
    .await?;
    enqueue_synthetic_packing_event(
        db,
        &boundary,
        &queue,
        &checking,
        102,
        2,
        json!({
            "company_id": COMPANY, "packing_list_id": 102, "packing_number": 102,
            "sales_order_id": order_id, "sales_order_number": order_number,
            "part_index": 2, "part_count": 2,
            "package": {"id": 1, "package_number": 1, "package_type": "Box"},
            "line": {"id": 2, "line_number": 2, "source_order_line_number": 2, "quantity": "3"}
        }),
    )
    .await?;
    let delivery_id_2 = run_until(&pool, &services, async {
        wait_for_intake(&checking, 102, "created").await
    })
    .await?
    .ok_or(Error::Invalid)?;
    let dlv2 = sales
        .get(db, &manager, COMPANY, "delivery", delivery_id_2)
        .await?;
    let dlv2_lines = dlv2.facts["lines"].as_array().ok_or(Error::Invalid)?;
    check(
        dlv2_lines.len() == 2
            && dlv2_lines[0]["quantity"].as_str() == Some("5")
            && dlv2_lines[1]["quantity"].as_str() == Some("1"),
        "second packing list bounded by order open quantities (5 and 1)",
    )?;

    // Zero open quantity: packing list 103 skips cleanly without failing or creating empty draft.
    enqueue_synthetic_packing_event(
        db,
        &boundary,
        &queue,
        &checking,
        103,
        1,
        json!({
            "company_id": COMPANY, "packing_list_id": 103, "packing_number": 103,
            "sales_order_id": order_id, "sales_order_number": order_number,
            "part_index": 1, "part_count": 1,
            "package": {"id": 1, "package_number": 1, "package_type": "Box"},
            "line": {"id": 1, "line_number": 1, "source_order_line_number": 1, "quantity": "2"}
        }),
    )
    .await?;
    run_until(&pool, &services, async {
        wait_for_intake(&checking, 103, "skipped").await?;
        Ok(())
    })
    .await?;
    let skip_reason: Option<String> = checking
        .query_one(
            "SELECT skip_reason FROM commerce_sales_packing_intakes WHERE tenant_id=$1 AND packing_list_id=103",
            &[&TENANT],
        )
        .await?
        .get(0);
    check(
        skip_reason.as_deref() == Some("no_open_quantity"),
        "packing list with zero open quantity is skipped cleanly",
    )?;

    // Standalone packing list (no sales_order_id) is acknowledged cleanly.
    enqueue_synthetic_packing_event(
        db,
        &boundary,
        &queue,
        &checking,
        104,
        1,
        json!({
            "company_id": COMPANY, "packing_list_id": 104, "packing_number": 104,
            "sales_order_id": null, "part_index": 1, "part_count": 1,
            "package": {"id": 1, "package_number": 1, "package_type": "Box"},
            "line": {"id": 1, "line_number": 1, "quantity": "1"}
        }),
    )
    .await?;
    run_until(&pool, &services, async {
        for _ in 0..200 {
            let done: Option<bool> = checking
                .query_opt(
                    "SELECT d.delivered_at IS NOT NULL FROM base_events_deliveries d \
                     JOIN base_events e ON e.id=d.event_id \
                     WHERE e.tenant_id=$1 AND e.event_key='packing_list:104:line:1' AND d.subscriber='commerce/sales.packing_completed'",
                    &[&TENANT],
                )
                .await?
                .map(|r| r.get(0));
            if done == Some(true) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        check(false, "timed out waiting for standalone packing_list 104 ack")
    })
    .await?;
    check(
        true,
        "standalone packing list without sales_order_id acknowledged cleanly",
    )?;

    // Cancelled sales order packing list skips cleanly.
    let (cancelled_id, cancelled_num) =
        create_confirmed_order(db, &plans, &manager, "PO-CANCEL").await?;
    write(
        db,
        &plans,
        &manager,
        "commerce.sales.order.transition",
        json!({
            "company_id": COMPANY,
            "id": cancelled_id,
            "revision": 2,
            "status": "cancelled",
            "reason": "Customer cancelled"
        }),
    )
    .await?;
    enqueue_synthetic_packing_event(
        db,
        &boundary,
        &queue,
        &checking,
        105,
        1,
        json!({
            "company_id": COMPANY, "packing_list_id": 105, "packing_number": 105,
            "sales_order_id": cancelled_id, "sales_order_number": cancelled_num,
            "part_index": 1, "part_count": 1,
            "package": {"id": 1, "package_number": 1, "package_type": "Box"},
            "line": {"id": 1, "line_number": 1, "source_order_line_number": 1, "quantity": "2"}
        }),
    )
    .await?;
    run_until(&pool, &services, async {
        wait_for_intake(&checking, 105, "skipped").await?;
        Ok(())
    })
    .await?;
    check(true, "packing list for cancelled order skips cleanly")?;

    // The owner still confirms draft delivery -> shipped -> delivered, emitting delivery_delivered v1.
    let shipped = write(
        db,
        &plans,
        &manager,
        "commerce.sales.delivery.transition",
        json!({
            "company_id": COMPANY,
            "id": delivery_id_1,
            "revision": 1,
            "status": "shipped"
        }),
    )
    .await?;
    if has_supply_chain {
        shipped_lines::verify(db, &services, &manager, order_id, packing_id_1).await?;
    }
    let ship_rev = shipped["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    write(
        db,
        &plans,
        &manager,
        "commerce.sales.delivery.transition",
        json!({
            "company_id": COMPANY,
            "id": delivery_id_1,
            "revision": ship_rev,
            "status": "delivered"
        }),
    )
    .await?;
    // The second draft already reserves the rest, but the seller still owes it.
    for (filter, expected) in [("to_deliver", true), ("delivered", false)] {
        let orders = sales
            .list(
                db,
                &manager,
                &[COMPANY],
                "order",
                "PO-PACK-01",
                filter,
                1,
                0,
            )
            .await?;
        check(
            orders.iter().any(|order| order.id == order_id) == expected,
            "part delivery stays open until the remaining draft is delivered",
        )?;
    }
    let delivered_rows = checking
        .query(
            "SELECT payload FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.delivery_delivered' AND subject=$2 ORDER BY id ASC",
            &[&TENANT, &format!("delivery:{delivery_id_1}")],
        )
        .await?;
    check(
        delivered_rows.len() == 2,
        "delivery transition emits 2 commerce/sales.delivery_delivered v1 events",
    )?;
    let ev1: Value = delivered_rows[0].get(0);
    let ev2: Value = delivered_rows[1].get(0);
    check(
        ev1["lines"][0]["lots"]
            == json!([
                {"lot_code": lot_a, "quantity": "3"},
                {"lot_code": lot_b, "quantity": "2"}
            ])
            && ev2["lines"][0]["lot_code"].as_str() == Some(lot_c.as_str())
            && ev2["lines"][0]["lots"] == json!([{"lot_code": lot_c, "quantity": "4"}]),
        "delivery_delivered v1 events preserve packed multi-lot and single-lot facts",
    )?;

    // Draft delivery lot override & clearing via commerce.sales.delivery.update (while keeping quantities immutable).
    let lot_order = write(
        db,
        &plans,
        &manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "reference": "SO-LOT-EDIT",
            "lines": [{
                "description": "Lot-editable item",
                "quantity": "6",
                "unit": "ctn",
                "unit_price": "20.00",
                "tax_code": "ZERO",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    let lot_order_id = lot_order["id"].as_i64().ok_or(Error::Invalid)?;
    write(
        db,
        &plans,
        &manager,
        "commerce.sales.order.transition",
        json!({
            "company_id": COMPANY,
            "id": lot_order_id,
            "revision": 1,
            "status": "confirmed"
        }),
    )
    .await?;
    let lot_dlv = write(
        db,
        &plans,
        &manager,
        "commerce.sales.delivery.create",
        json!({
            "company_id": COMPANY,
            "order_id": lot_order_id,
            "lines": [{"order_line_number": 1, "quantity": "4", "lot_code": "LOT-INIT"}]
        }),
    )
    .await?;
    let lot_dlv_id = lot_dlv["id"].as_i64().ok_or(Error::Invalid)?;
    check(
        lot_dlv["record"]["facts"]["lines"][0]["lot_code"] == "LOT-INIT"
            && lot_dlv["record"]["facts"]["lines"][0]["lots"]
                == json!([{"lot_code": "LOT-INIT", "quantity": "4"}]),
        "delivery.create accepts optional lot_code",
    )?;
    let lot_dlv_upd = write(
        db,
        &plans,
        &manager,
        "commerce.sales.delivery.update",
        json!({
            "company_id": COMPANY,
            "id": lot_dlv_id,
            "revision": 1,
            "lines": [{
                "line_number": 1,
                "lots": [
                    {"lot_code": "LOT-X", "quantity": "1.5"},
                    {"lot_code": "LOT-Y", "quantity": "2.5"}
                ]
            }]
        }),
    )
    .await?;
    check(
        lot_dlv_upd["record"]["revision"] == 2
            && lot_dlv_upd["record"]["facts"]["lines"][0]
                .get("lot_code")
                .is_none()
            && lot_dlv_upd["record"]["facts"]["lines"][0]["lots"]
                == json!([
                    {"lot_code": "LOT-X", "quantity": "1.5"},
                    {"lot_code": "LOT-Y", "quantity": "2.5"}
                ]),
        "delivery.update replaces draft lot allocations and increments revision",
    )?;
    // DB trigger refuses changing draft delivery quantity while permitting lot updates.
    {
        let client = db.get().await?;
        let qty_tamper = client
            .execute(
                "UPDATE commerce_sales_documents SET facts = jsonb_set(facts, '{lines,0,quantity}', '\"5\"') WHERE tenant_id=$1 AND id=$2",
                &[&TENANT, &lot_dlv_id],
            )
            .await
            .is_err();
        check(
            qty_tamper,
            "database snapshot trigger still refuses changing draft delivery quantities",
        )?;
    }
    db.release();
    let lot_dlv_cleared = write(
        db,
        &plans,
        &manager,
        "commerce.sales.delivery.update",
        json!({
            "company_id": COMPANY,
            "id": lot_dlv_id,
            "revision": 2,
            "lines": [{"line_number": 1, "lots": []}]
        }),
    )
    .await?;
    check(
        lot_dlv_cleared["record"]["revision"] == 3
            && lot_dlv_cleared["record"]["facts"]["lines"][0]
                .get("lot_code")
                .is_none()
            && lot_dlv_cleared["record"]["facts"]["lines"][0]
                .get("lots")
                .is_none(),
        "delivery.update clears lot allocations back to default oldest-first",
    )?;

    // A walkthrough account that holds no Commerce capability.
    let outsider = {
        let client = db.get().await?;
        auth.authenticate(&**client, TENANT, 2, "walkthrough".into())
            .await?
    };
    db.release();
    quotation_port::run(db, &services, &checking, &manager, &outsider).await?;
    let quotation_id: i64 = checking
        .query_one(
            "SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND kind='quotation' AND facts->>'reference'='Q-1001'",
            &[&TENANT],
        )
        .await?
        .get(0);
    {
        let client = db.get().await?;
        client
            .execute(
                "UPDATE commerce_sales_documents SET facts = jsonb_set(jsonb_set(facts, '{lines,0,tax_code}', '\"NONE\"'), '{lines,0,tax_rate}', '\"6\"') WHERE tenant_id=$1 AND id=$2",
                &[&TENANT, &quotation_id],
            )
            .await?;
    }
    db.release();
    let stored = sales
        .get(db, &manager, COMPANY, "quotation", quotation_id)
        .await?;
    check(
        stored.facts["lines"][0]["tax_code"] == "NONE"
            && stored.facts["lines"][0]["tax_rate"] == "6",
        "a stored line with NONE and a positive rate stays readable",
    )?;
    let updated = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.update",
        json!({
            "company_id": COMPANY,
            "id": quotation_id,
            "revision": stored.revision,
            "reference": "Q-1001-kept",
        }),
    )
    .await?;
    check(
        updated["record"]["facts"]["lines"][0]["tax_code"] == "NONE"
            && updated["record"]["facts"]["lines"][0]["tax_rate"] == "6"
            && updated["record"]["facts"]["reference"] == "Q-1001-kept",
        "an update that omits lines keeps the stored tax code and rate",
    )?;
    order_port::run(db, &services, &checking, &plans, &manager, &outsider).await?;
    counter_sale::run(db, &services, &plans, &checking, &manager, &grants, &admin).await?;
    let registry = services.get::<bilibi_agent_api::Registry>("base/agent_api.registry")?;
    check(
        !sales.tax_codes_available() && sales.tax_codes(db, &manager, COMPANY).await?.is_none(),
        "unmounted standalone Commerce reports tax_codes_available() == false and Ok(None)",
    )?;
    let unmounted_tax = &registry
        .read(
            db,
            &manager,
            "commerce.sales.tax_codes.list",
            &json!({"company_id": COMPANY}),
        )
        .await
        .map_err(|_| Error::Invalid)?["result"];
    check(
        unmounted_tax["catalog_mounted"] == false
            && unmounted_tax["items"].as_array().is_some_and(Vec::is_empty),
        "unmounted commerce.sales.tax_codes.list reports catalog_mounted: false and empty items",
    )?;
    reads::run(
        db, &services, &registry, &plans, &sales, &checking, &auth, &manager, &outsider,
    )
    .await?;
    contracts::run(db, &registry, &plans, &checking, &manager).await?;
    worksheet_grid::run(db, &services, &plans, &sales, &checking, &manager).await?;
    duplicate::run(
        db, &services, &registry, &plans, &sales, &boundary, &checking, &manager, &outsider,
    )
    .await?;
    line_patch::run(
        db, &registry, &plans, &sales, &boundary, &checking, &manager, &outsider,
    )
    .await?;
    quotation_print_email::run(
        db, &pool, &services, &registry, &plans, &sales, &boundary, &grants, &checking, &auth,
        &admin, &manager, &outsider,
    )
    .await?;
    unit_price::run(db, &services, &plans, &checking, &manager, &grants, &admin).await?;
    price_follow::run(db, &services, &plans, &sales, &checking, &manager).await?;
    chaining::run(db, &registry, &plans, &checking, &manager, &outsider).await?;
    external_source::run(db, &services, &plans, &checking, &manager).await?;
    delivery_lots::run(
        db, &pool, &services, &plans, &sales, &boundary, &queue, &checking, &manager,
    )
    .await?;

    margins::run(db, &services, &plans, &manager, &grants, &admin).await?;
    history::run(db, &services, &plans, &manager, &grants, &admin).await?;

    println!("ALL WALKTHROUGH CHECKS PASSED");
    Ok(())
}
