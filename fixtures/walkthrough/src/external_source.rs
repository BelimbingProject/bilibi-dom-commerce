//! Loaded orders and deliveries stay under the other system. The page and the
//! operations refuse invoicing and cancellation, and finishing publishes no
//! invoice or stock event.
use crate::{check, write, Held, COMPANY, TENANT};
use bilibi_agent_api::{
    page::PageContracts,
    plans::{PlannedOperation, Plans},
    Registry,
};
use bilibi_database::{page_write, Db, Error, Result};
use bilibi_module_registry::{
    contributions::{Embed, EmbedContext, EMBEDS},
    Contribution, Services,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    download::{DownloadRequest, DownloadService},
    page::{LiveInput, LiveRequest, PageRequest, PageService, PanelSpec},
};
use bilibi_walkthrough_fixture::Checking;
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};

const MASTER: &str = "This record was loaded from another system, which is the master. It cannot change status, be released, be cancelled, be invoiced, or gain a delivery order here.";
const SOURCE: &str = "Previous ledger";
const ON: &str = "2024-06-01";
const LOADED_ORDER: &str = "commerce/sales.loaded_order";
const LOADED_DELIVERY: &str = "commerce/sales.loaded_delivery";
const FINISH_LOADED: &str = "commerce/sales.finish_loaded";
const LOAD_ACTION: &str = "walkthrough.loaded-sales";

fn line(description: &str) -> Value {
    json!({
        "description": description,
        "quantity": "2",
        "unit": "pcs",
        "unit_price": "10.00",
        "tax_code": "ZERO",
        "tax_rate": "0",
    })
}

fn port_message(answer: &Value, field: &str) -> String {
    answer["refused"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["field"] == field))
        .and_then(|item| item["message"].as_str())
        .unwrap_or("")
        .to_owned()
}

async fn load(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    port: &str,
    body: &Value,
) -> Result<Value> {
    let ports = services.get::<bilibi_ports::Ports>(bilibi_ports::SERVICE)?;
    let boundary = services.get::<bilibi_database::MutationBoundary>("base/database.mutations")?;
    let mut tx = boundary
        .begin(db.get_mut().await?, scope.mutation_context(LOAD_ACTION))
        .await?;
    let answer: Value = match ports.write(&mut tx, scope, port, body).await {
        Ok(value) => value,
        Err(error) => {
            eprintln!("load {port} failed: {error:?}");
            return Err(Error::Invalid);
        }
    };
    if answer.get("refused").is_some() {
        drop(tx);
        db.release();
        return Ok(answer);
    }
    tx.commit().await?;
    Ok(answer)
}

async fn trigger_blocks(db: &mut Db, id: i64, sql: &str, message: &str) -> Result<bool> {
    let client = db.get().await?;
    let changed = client.execute(sql, &[&TENANT, &id]).await;
    db.release();
    Ok(match changed {
        Err(error) => error
            .as_db_error()
            .is_some_and(|db_err| db_err.message().contains(message)),
        Ok(_) => false,
    })
}

async fn preview(
    db: &mut Db,
    plans: &Plans,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<Value> {
    plans
        .preview(
            db,
            &Held(scope),
            &[PlannedOperation {
                key: key.into(),
                input,
            }],
        )
        .await
        .map_err(|error| {
            eprintln!("preview {key} failed: {error:?}");
            Error::Invalid
        })
}

fn message(preview: &Value, field: &str) -> String {
    preview["results"][0]["error"]["fields"][field]
        .as_array()
        .and_then(|items| items.first())
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn refused_master(preview: &Value, field: &str) -> bool {
    preview["valid"] == false && message(preview, field) == MASTER
}

async fn event_count(checking: &Checking, name: &str, subject: &str) -> Result<i64> {
    Ok(checking
        .query_one(
            "SELECT count(*)::bigint FROM base_events WHERE tenant_id=$1 AND name=$2 AND subject=$3",
            &[&TENANT, &name, &subject],
        )
        .await?
        .get(0))
}

pub(crate) async fn credential(db: &mut Db, services: &Services) -> Result<String> {
    Ok(services
        .get::<bilibi_user::UserService>("core/user.accounts")?
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?
        .token)
}

async fn render_detail(
    pages: &PageService<Scope, Error>,
    db: &mut Db,
    scope: &Scope,
    operation: &'static str,
    id: i64,
) -> Result<String> {
    let path = HashMap::from([("id".into(), id.to_string())]);
    let query = HashMap::new();
    Ok(pages
        .0
        .render(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .html)
}

async fn post_detail(
    pages: &PageService<Scope, Error>,
    contracts: &PageContracts,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    operation: &'static str,
    id: i64,
    event_name: &str,
    event: &Value,
) -> Result<String> {
    let path = HashMap::from([("id".into(), id.to_string())]);
    let query = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    // Mount does not load the record. The first update does, and the event
    // reads that record, so a params update has to come first.
    state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Params(&query),
        })
        .await?;
    let html = page_write::during(
        page_write::Event {
            service: "commerce/sales.pages",
            name: event_name.into(),
            permit: contracts.permit("commerce/sales.pages", event_name),
        },
        state.update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(event),
        }),
    )
    .await
    .map_err(|error| {
        eprintln!("page event {event_name} failed: {error}");
        Error::Invalid
    })?
    .html;
    Ok(html)
}

async fn mounted_panels(
    pages: &PageService<Scope, Error>,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    operation: &'static str,
    id: i64,
) -> Result<Vec<PanelSpec>> {
    let path = HashMap::from([("id".into(), id.to_string())]);
    let query = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Params(&query),
        })
        .await?;
    Ok(state.panels())
}

fn header_action_panel_ids(record_kind: &str, action_slot: &str) -> BTreeSet<String> {
    inventory::iter::<Contribution>
        .into_iter()
        .filter(|entry| entry.consumer == EMBEDS)
        .filter_map(|entry| {
            let embed = entry.get::<Embed>().ok()?;
            match embed.context {
                EmbedContext::Record { kind }
                    if kind == record_kind && embed.slot == action_slot =>
                {
                    Some(format!(
                        "sales-record-panel-{}",
                        entry.id.replace(['.', '/'], "-")
                    ))
                }
                _ => None,
            }
        })
        .collect()
}

fn uses_standard_panel_path(panel: &PanelSpec) -> bool {
    let keys: BTreeSet<String> = panel.path.keys().cloned().collect();
    keys == BTreeSet::from([
        "company_id".into(),
        "id".into(),
        "kind".into(),
        "panel".into(),
        "status".into(),
    ])
}

fn hides_loaded_actions(html: &str, reference: &str) -> bool {
    // The page shows the load date in the same form as the other dates.
    html.contains("Loaded from Previous ledger on ")
        && html.contains(&format!(
            "Reference {reference}. The other system is the master."
        ))
        && !html.contains("commerce-status-fold")
        && !html.contains("Create draft invoice")
        && !html.contains(">Release<")
        && !html.contains("value=\"cancelled\"")
        && !html.contains("+ Delivery order")
        && !html.contains("+ Sales return")
}

pub async fn run(
    db: &mut Db,
    services: &Services,
    plans: &Plans,
    checking: &Checking,
    manager: &Scope,
) -> Result<()> {
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let delivery_print =
        services.get::<DownloadService<Scope, Error>>("commerce/sales.delivery-print")?;
    let token = credential(db, services).await?;

    {
        let client = db.get().await?;
        let finish = registry
            .describe(&**client, manager, "commerce.sales.external.finish")
            .await;
        let guide = registry
            .guide(&**client, manager, "commerce.sales.external")
            .await;
        let quotation_guide = registry
            .guide(&**client, manager, "commerce.sales.quotation")
            .await
            .map_err(|_| Error::Invalid)?;
        let quotation_body = quotation_guide["body"].as_str().unwrap_or("");
        check(
            finish.is_err()
                && guide.is_err()
                && !quotation_body.is_empty()
                && !quotation_body.contains("commerce.sales.external.finish")
                && !quotation_body.contains("commerce.sales.external.load"),
            "finish and the external guide are not agent operations, and the quotation guide does not describe them",
        )?;
        for key in [
            "commerce.sales.order.create",
            "commerce.sales.delivery.create",
            "commerce.sales.counter_sale.post",
        ] {
            let described = registry
                .describe(&**client, manager, key)
                .await
                .map_err(|_| Error::Invalid)?;
            let properties = described["input"]["properties"].as_object();
            check(
                properties.is_some_and(|props| {
                    [
                        "external_source",
                        "external_reference",
                        "external_on",
                        "status",
                    ]
                    .iter()
                    .all(|field| !props.contains_key(*field))
                }),
                &format!("{key} input schema does not advertise external source fields or status"),
            )?;
        }
    }
    db.release();

    let person = preview(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": [line("Ordinary attempt")],
            "external_source": SOURCE,
            "external_reference": "NO-PERSON",
            "external_on": ON,
        }),
    )
    .await?;
    check(
        person["valid"] == false
            && message(&person, "external_source") == "is not a field of this operation",
        "a person cannot set an external source on a sales order",
    )?;

    let unmarked_load_order = load(
        db,
        services,
        manager,
        LOADED_ORDER,
        &json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": [line("Missing external mark")],
        }),
    )
    .await?;
    check(
        !port_message(&unmarked_load_order, "external_source").is_empty(),
        "the loaded order write port refuses an order without external source fields",
    )?;

    let empty_confirmed = load(
        db,
        services,
        manager,
        LOADED_ORDER,
        &json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "status": "confirmed",
            "lines": [],
            "external_source": SOURCE,
            "external_reference": "NO-LINES",
            "external_on": ON,
        }),
    )
    .await?;
    check(
        port_message(&empty_confirmed, "lines")
            == "Add at least one line before confirming this sales order.",
        "a confirmed loaded order without lines is refused",
    )?;

    let counter_external = preview(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": [line("Counter attempt")],
            "external_source": SOURCE,
            "external_reference": "NO-COUNTER",
            "external_on": ON,
        }),
    )
    .await?;
    let counter_status = preview(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": [line("Counter status attempt")],
            "status": "confirmed",
        }),
    )
    .await?;
    check(
        counter_external["valid"] == false
            && !message(&counter_external, "external_source").is_empty()
            && counter_status["valid"] == false
            && !message(&counter_status, "status").is_empty(),
        "counter sale refuses external source fields and status on preview",
    )?;

    let open = load(
        db,
        services,
        manager,
        LOADED_ORDER,
        &json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "status": "confirmed",
            "lines": [line("Open loaded order")],
            "external_source": SOURCE,
            "external_reference": "OPEN-1",
            "external_on": ON,
        }),
    )
    .await?;
    let open_id = open["id"].as_i64().ok_or(Error::Invalid)?;
    let open_number = open["number"].as_str().unwrap_or("").to_owned();
    let open_subject = format!("order:{open_id}");
    check(
        open["record"]["status"] == "confirmed"
            && open["record"]["external_source"] == SOURCE
            && open["record"]["external_reference"] == "OPEN-1"
            && open["record"]["external_on"] == ON
            && event_count(checking, "commerce/sales.order_confirmed", &open_subject).await? == 0
            && event_count(
                checking,
                "commerce/sales.order_status_changed",
                &open_subject,
            )
            .await?
                == 0
            && event_count(checking, "commerce/sales.order_created", &open_subject).await? == 0,
        "a loaded confirmed order keeps the source mark and publishes no create or confirmation event",
    )?;
    let open_by_item = registry
        .read(
            db,
            manager,
            "commerce.sales.by_item",
            &json!({"company_id": COMPANY}),
        )
        .await
        .map_err(|_| Error::Invalid)?;
    check(
        open_by_item["result"]["items"]
            .as_array()
            .is_some_and(|items| {
                items
                    .iter()
                    .all(|item| item["description"] != "Open loaded order")
            }),
        "a loaded confirmed order is excluded from sales by item",
    )?;

    let open_page = render_detail(&pages, db, manager, "order", open_id).await?;
    let order_action_panels =
        header_action_panel_ids("commerce/sales.order", "record.sales_order.actions");
    let open_panels = mounted_panels(&pages, db, manager, &token, "order", open_id).await?;
    check(
        hides_loaded_actions(&open_page, "OPEN-1")
            && open_panels
                .iter()
                .all(|panel| !order_action_panels.contains(&panel.id) && uses_standard_panel_path(panel)),
        "a loaded sales order page names the source and hides Change status, Release, Cancel, Create draft invoice, + Delivery order and header action panels",
    )?;

    let cancel_page = post_detail(
        &pages,
        &contracts,
        db,
        manager,
        &token,
        "order",
        open_id,
        "order_transition",
        &json!({"type":"order_transition","form[status]":"cancelled","form[reason]":"Already closed"}),
    )
    .await?;
    let invoice_page = post_detail(
        &pages,
        &contracts,
        db,
        manager,
        &token,
        "order",
        open_id,
        "create_invoice",
        &json!({"type":"create_invoice"}),
    )
    .await?;
    check(
        cancel_page.contains(MASTER) && invoice_page.contains(MASTER),
        "the sales order page refuses Cancel and Create draft invoice",
    )?;

    {
        let who = manager;
        let label = "a person";
        let cancel = preview(
            db,
            plans,
            who,
            "commerce.sales.order.transition",
            json!({"company_id": COMPANY, "id": open_id, "revision": 1, "status": "cancelled", "reason": "Already closed"}),
        )
        .await?;
        let invoice = preview(
            db,
            plans,
            who,
            "commerce.sales.document.invoice",
            json!({"company_id": COMPANY, "id": open_id, "revision": 1, "kind": "order"}),
        )
        .await?;
        let another = preview(
            db,
            plans,
            who,
            "commerce.sales.delivery.create",
            json!({"company_id": COMPANY, "order_id": open_id}),
        )
        .await?;
        let returned = preview(
            db,
            plans,
            who,
            "commerce.sales.return.create",
            json!({"company_id": COMPANY, "order_id": open_id}),
        )
        .await?;
        check(
            refused_master(&cancel, "status")
                && refused_master(&invoice, "status")
                && refused_master(&another, "order_id")
                && refused_master(&returned, "order_id"),
            &format!(
                "{label} cannot cancel, invoice, add a delivery or add a return on a loaded order"
            ),
        )?;
    }

    let draft = load(
        db,
        services,
        manager,
        LOADED_ORDER,
        &json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": [line("Draft loaded order")],
            "external_source": SOURCE,
            "external_reference": "OPEN-DRAFT",
            "external_on": ON,
        }),
    )
    .await?;
    let draft_id = draft["id"].as_i64().ok_or(Error::Invalid)?;
    let confirm = preview(
        db,
        plans,
        manager,
        "commerce.sales.order.transition",
        json!({"company_id": COMPANY, "id": draft_id, "revision": 1, "status": "confirmed"}),
    )
    .await?;
    let draft_page = render_detail(&pages, db, manager, "order", draft_id).await?;
    let draft_edit = preview(
        db,
        plans,
        manager,
        "commerce.sales.order.update",
        json!({"company_id": COMPANY, "id": draft_id, "revision": 1, "reference": "changed"}),
    )
    .await?;
    let draft_lines = preview(
        db,
        plans,
        manager,
        "commerce.sales.order.patch_lines",
        json!({"company_id": COMPANY, "id": draft_id, "revision": 1, "changes": [{"action": "update", "line_number": 1, "description": "Changed"}]}),
    )
    .await?;
    let draft_ship = preview(
        db,
        plans,
        manager,
        "commerce.sales.order.update_shipping",
        json!({"company_id": COMPANY, "id": draft_id, "revision": 1, "vessel_voyage": "MV Example"}),
    )
    .await?;
    check(
        draft["record"]["status"] == "draft"
            && refused_master(&confirm, "status")
            && refused_master(&draft_edit, "status")
            && refused_master(&draft_lines, "lines")
            && message(&draft_ship, "shipping")
                == "Shipping details cannot be updated on a sales order loaded from another system."
            && !draft_page.contains("commerce-status-fold")
            && !draft_page.contains(">Release<")
            && !draft_page.contains("data-editable=\"true\"")
            && !draft_page.contains("doc-customer-form")
            && trigger_blocks(
                db,
                draft_id,
                "UPDATE commerce_sales_documents SET facts = facts || '{\"note\":\"changed\"}'::jsonb WHERE tenant_id=$1 AND id=$2",
                "Commerce document facts are immutable",
            )
            .await?
            && trigger_blocks(
                db,
                draft_id,
                "UPDATE commerce_sales_documents SET shipping = shipping || '{\"vessel_voyage\":\"MV Example\"}'::jsonb WHERE tenant_id=$1 AND id=$2",
                "Commerce order shipping metadata is immutable",
            )
            .await?,
        "a loaded draft order cannot be confirmed, released, edited, or have its facts or shipping changed",
    )?;

    let delivery = load(
        db,
        services,
        manager,
        LOADED_DELIVERY,
        &json!({
            "company_id": COMPANY,
            "order_id": open_id,
            "external_source": SOURCE,
            "external_reference": "OPEN-1-DO",
            "external_on": ON,
        }),
    )
    .await?;
    let delivery_id = delivery["id"].as_i64().ok_or(Error::Invalid)?;
    let delivery_subject = format!("delivery:{delivery_id}");
    let delivery_page = render_detail(&pages, db, manager, "delivery", delivery_id).await?;
    let delivery_action_panels =
        header_action_panel_ids("commerce/sales.delivery", "record.sales_delivery.actions");
    let delivery_panels =
        mounted_panels(&pages, db, manager, &token, "delivery", delivery_id).await?;
    check(
        delivery["record"]["status"] == "draft"
            && delivery["record"]["external_source"] == SOURCE
            && hides_loaded_actions(&delivery_page, "OPEN-1-DO")
            && delivery_panels.iter().all(|panel| {
                !delivery_action_panels.contains(&panel.id) && uses_standard_panel_path(panel)
            }),
        "the data load can save a marked delivery, and the page hides the same actions and header action panels",
    )?;
    let deliver_page = post_detail(
        &pages,
        &contracts,
        db,
        manager,
        &token,
        "delivery",
        delivery_id,
        "delivery_transition",
        &json!({"type":"delivery_transition","form[status]":"delivered","form[reason]":""}),
    )
    .await?;
    check(
        deliver_page.contains(MASTER),
        "the delivery page refuses Delivered",
    )?;
    {
        let who = manager;
        let label = "a person";
        let shipped = preview(
            db,
            plans,
            who,
            "commerce.sales.delivery.transition",
            json!({"company_id": COMPANY, "id": delivery_id, "revision": 1, "status": "shipped"}),
        )
        .await?;
        let delivered = preview(
            db,
            plans,
            who,
            "commerce.sales.delivery.transition",
            json!({"company_id": COMPANY, "id": delivery_id, "revision": 1, "status": "delivered"}),
        )
        .await?;
        let cancelled = preview(
            db,
            plans,
            who,
            "commerce.sales.delivery.transition",
            json!({"company_id": COMPANY, "id": delivery_id, "revision": 1, "status": "cancelled", "reason": "Already closed"}),
        )
        .await?;
        check(
            refused_master(&shipped, "status")
                && refused_master(&delivered, "status")
                && refused_master(&cancelled, "status"),
            &format!("{label} cannot ship, deliver or cancel a loaded delivery"),
        )?;
    }

    let agent_delivery = preview(
        db,
        plans,
        manager,
        "commerce.sales.delivery.create",
        json!({
            "company_id": COMPANY,
            "order_id": open_id,
            "external_source": SOURCE,
            "external_reference": "NO-AGENT",
            "external_on": ON,
        }),
    )
    .await?;
    check(
        agent_delivery["valid"] == false
            && message(&agent_delivery, "external_source") == "is not a field of this operation",
        "an agent connection cannot mark a delivery",
    )?;
    let finished_delivery = load(
        db,
        services,
        manager,
        FINISH_LOADED,
        &json!({"company_id": COMPANY, "id": delivery_id, "revision": 1, "kind": "delivery"}),
    )
    .await?;
    let finished_order = load(
        db,
        services,
        manager,
        FINISH_LOADED,
        &json!({"company_id": COMPANY, "id": open_id, "revision": 1, "kind": "order"}),
    )
    .await?;
    let finished_draft = load(
        db,
        services,
        manager,
        FINISH_LOADED,
        &json!({"company_id": COMPANY, "id": draft_id, "revision": 1, "kind": "order"}),
    )
    .await?;
    check(
        finished_delivery["record"]["status"] == "finished"
            && finished_order["record"]["status"] == "finished"
            && finished_draft["record"]["status"] == "finished"
            && event_count(
                checking,
                "commerce/sales.delivery_delivered",
                &delivery_subject,
            )
            .await?
                == 0
            && event_count(checking, "commerce/sales.order_confirmed", &open_subject).await? == 0
            && event_count(
                checking,
                "commerce/sales.order_status_changed",
                &open_subject,
            )
            .await?
                == 0
            && event_count(
                checking,
                "commerce/sales.order_confirmed",
                &format!("order:{draft_id}"),
            )
            .await?
                == 0,
        "finished is not cancelled and publishes no invoice or stock event",
    )?;

    let finished_page = render_detail(&pages, db, manager, "order", open_id).await?;
    check(
        finished_page.contains("Finished") && !finished_page.contains(">Cancelled<"),
        "a finished loaded order reads as Finished",
    )?;
    let finished_by_item = registry
        .read(
            db,
            manager,
            "commerce.sales.by_item",
            &json!({"company_id": COMPANY}),
        )
        .await
        .map_err(|_| Error::Invalid)?;
    check(
        finished_by_item["result"]["items"]
            .as_array()
            .is_some_and(|items| {
                items
                    .iter()
                    .all(|item| item["description"] != "Open loaded order")
            }),
        "a finished loaded order stays excluded from sales by item",
    )?;
    let orders = registry
        .read(
            db,
            manager,
            "commerce.sales.order.list",
            &json!({"company_id": COMPANY, "status": "finished"}),
        )
        .await
        .map_err(|_| Error::Invalid)?["result"]
        .clone();
    let cancelled = registry
        .read(
            db,
            manager,
            "commerce.sales.order.list",
            &json!({"company_id": COMPANY, "status": "cancelled", "search": open_number}),
        )
        .await
        .map_err(|_| Error::Invalid)?["result"]
        .clone();
    let by_reference = registry
        .read(
            db,
            manager,
            "commerce.sales.order.list",
            &json!({"company_id": COMPANY, "search": "open-1"}),
        )
        .await
        .map_err(|_| Error::Invalid)?["result"]
        .clone();
    let missed_reference = registry
        .read(
            db,
            manager,
            "commerce.sales.order.list",
            &json!({"company_id": COMPANY, "search": "no-such-reference"}),
        )
        .await
        .map_err(|_| Error::Invalid)?["result"]
        .clone();
    check(
        by_reference["total"] == 1
            && by_reference["items"].as_array().is_some_and(|items| {
                items.len() == 1
                    && items[0]["number"].as_str() == Some(open_number.as_str())
                    && items[0]["facts"]["reference"]
                        .as_str()
                        .is_none_or(str::is_empty)
            })
            && missed_reference["total"] == 0,
        "the order search and its count match the structured external reference when no composed reference exists",
    )?;
    let deliveries = registry
        .read(
            db,
            manager,
            "commerce.sales.delivery.list",
            &json!({"company_id": COMPANY, "status": "finished"}),
        )
        .await
        .map_err(|_| Error::Invalid)?["result"]
        .clone();
    let lists_finished = |body: &Value, number: &str| {
        body["items"].as_array().is_some_and(|items| {
            items
                .iter()
                .any(|item| item["number"].as_str() == Some(number) && item["status"] == "finished")
        })
    };
    let not_cancelled = cancelled["total"] == 0;
    let query = HashMap::new();
    let path = HashMap::new();
    let order_list = pages
        .0
        .render(PageRequest {
            db,
            operation: "orders",
            scope: Some(manager),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .html;
    let delivery_list = pages
        .0
        .render(PageRequest {
            db,
            operation: "deliveries",
            scope: Some(manager),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .html;
    let delivery_number = finished_delivery["number"].as_str().unwrap_or("");
    check(
        lists_finished(&orders, &open_number)
            && lists_finished(&deliveries, delivery_number)
            && not_cancelled
            && order_list.contains("value=\"finished\"")
            && order_list.contains(">Finished<")
            && delivery_list.contains("value=\"finished\"")
            && delivery_list.contains(">Finished<"),
        "order and delivery lists can filter Finished, and a finished order is not under Cancelled",
    )?;

    let delivery_pdf = delivery_print
        .0
        .serve(DownloadRequest {
            operation: "delivery_pdf",
            scope: manager,
            path: &HashMap::from([("id".into(), delivery_id.to_string())]),
            query: &HashMap::new(),
            db,
        })
        .await?;
    check(
        delivery_pdf.content_type == "application/pdf" && delivery_pdf.bytes.starts_with(b"%PDF-"),
        "a finished delivery can download its PDF",
    )?;

    let finished_shipping = preview(
        db,
        plans,
        manager,
        "commerce.sales.order.update_shipping",
        json!({
            "company_id": COMPANY,
            "id": open_id,
            "revision": 2,
            "vessel_voyage": "MV Example"
        }),
    )
    .await?;
    check(
        finished_shipping["valid"] == false
            && message(&finished_shipping, "status")
                == "Shipping details cannot be updated on a finished sales order.",
        "updating shipping on a finished order says it is finished, not cancelled",
    )?;

    let finish_again = load(
        db,
        services,
        manager,
        FINISH_LOADED,
        &json!({"company_id": COMPANY, "id": open_id, "revision": 2, "kind": "order"}),
    )
    .await?;
    check(
        !port_message(&finish_again, "status").is_empty(),
        "the data load refuses a record that is already finished",
    )?;

    let quote = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "lines": [line("Quoted item")],
        }),
    )
    .await?;
    let quote_id = quote["id"].as_i64().ok_or(Error::Invalid)?;
    let _ = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.transition",
        json!({"company_id": COMPANY, "id": quote_id, "revision": 1, "status": "accepted"}),
    )
    .await?;
    let quote_external = preview(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "quotation_id": quote_id,
            "external_source": SOURCE,
            "external_reference": "QUOTE-EXT",
            "external_on": ON,
        }),
    )
    .await?;
    let quote_status = preview(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "quotation_id": quote_id,
            "status": "confirmed",
        }),
    )
    .await?;
    let quote_loaded = load(
        db,
        services,
        manager,
        LOADED_ORDER,
        &json!({
            "company_id": COMPANY,
            "quotation_id": quote_id,
        }),
    )
    .await?;
    check(
        quote_external["valid"] == false
            && !message(&quote_external, "external_source").is_empty()
            && quote_status["valid"] == false
            && !message(&quote_status, "status").is_empty()
            && !port_message(&quote_loaded, "quotation_id").is_empty(),
        "an order created from a quotation refuses external source fields, status, and the loaded order port",
    )?;

    let plain = write(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": [line("Unmarked order")],
        }),
    )
    .await?;
    let plain_id = plain["id"].as_i64().ok_or(Error::Invalid)?;
    let finish_unmarked = load(
        db,
        services,
        manager,
        FINISH_LOADED,
        &json!({"company_id": COMPANY, "id": plain_id, "revision": 1, "kind": "order"}),
    )
    .await?;
    check(
        !port_message(&finish_unmarked, "status").is_empty(),
        "the data load refuses to finish an ordinary order",
    )?;
    let confirmed = write(
        db,
        plans,
        manager,
        "commerce.sales.order.transition",
        json!({"company_id": COMPANY, "id": plain_id, "revision": 1, "status": "confirmed"}),
    )
    .await?;
    check(
        confirmed["record"]["status"] == "confirmed"
            && confirmed["record"].get("external_source").is_none()
            && event_count(
                checking,
                "commerce/sales.order_confirmed",
                &format!("order:{plain_id}"),
            )
            .await?
                == 1,
        "an unmarked order still confirms and publishes the confirmation event",
    )?;
    let marked_delivery = load(
        db,
        services,
        manager,
        LOADED_DELIVERY,
        &json!({
            "company_id": COMPANY,
            "order_id": plain_id,
            "external_source": SOURCE,
            "external_reference": "PLAIN-DO",
            "external_on": ON,
        }),
    )
    .await?;
    let unmarked_load_delivery = load(
        db,
        services,
        manager,
        LOADED_DELIVERY,
        &json!({
            "company_id": COMPANY,
            "order_id": plain_id,
        }),
    )
    .await?;
    check(
        port_message(&marked_delivery, "order_id")
            == "A delivery loaded from another system needs a sales order that was loaded too."
            && !port_message(&unmarked_load_delivery, "external_source").is_empty(),
        "the loaded delivery write port refuses an unmarked order or omitted external source fields",
    )?;
    let ordinary_delivery = write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.create",
        json!({"company_id": COMPANY, "order_id": plain_id}),
    )
    .await?;
    let ordinary_delivery_id = ordinary_delivery["id"].as_i64().ok_or(Error::Invalid)?;
    let plain_panels = mounted_panels(&pages, db, manager, &token, "order", plain_id).await?;
    let ordinary_delivery_panels = mounted_panels(
        &pages,
        db,
        manager,
        &token,
        "delivery",
        ordinary_delivery_id,
    )
    .await?;
    let open_panel_ids: BTreeSet<&str> = open_panels.iter().map(|p| p.id.as_str()).collect();
    let delivery_panel_ids: BTreeSet<&str> =
        delivery_panels.iter().map(|p| p.id.as_str()).collect();
    check(
        plain_panels
            .iter()
            .filter(|panel| !order_action_panels.contains(&panel.id))
            .all(|panel| open_panel_ids.contains(panel.id.as_str()))
            && ordinary_delivery_panels
                .iter()
                .filter(|panel| !delivery_action_panels.contains(&panel.id))
                .all(|panel| delivery_panel_ids.contains(panel.id.as_str())),
        "marked orders and deliveries keep their bottom context panels",
    )?;
    let ordinary_confirm = post_detail(
        &pages,
        &contracts,
        db,
        manager,
        &token,
        "delivery",
        ordinary_delivery_id,
        "delivery_transition",
        &json!({"type":"delivery_transition","form[status]":"delivered","form[reason]":""}),
    )
    .await?;
    check(
        ordinary_confirm.contains("This prepares an invoice."),
        "Delivered on an ordinary delivery says that it prepares an invoice",
    )?;
    let delivered = write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": COMPANY, "id": ordinary_delivery_id, "revision": 1, "status": "delivered"}),
    )
    .await?;
    check(
        delivered["record"]["status"] == "delivered"
            && event_count(
                checking,
                "commerce/sales.delivery_delivered",
                &format!("delivery:{ordinary_delivery_id}"),
            )
            .await?
                == 1,
        "an ordinary delivery still publishes the invoice and stock event",
    )?;
    Ok(())
}
