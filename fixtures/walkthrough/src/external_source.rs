//! Loaded orders and deliveries stay under the other system. The page and the
//! operations refuse invoicing and cancellation, and finishing publishes no
//! invoice or stock event.
use crate::{check, write, Held, COMPANY, TENANT};
use bilibi_agent_api::{
    page::PageContracts,
    plans::{PlannedOperation, Plans},
    Registry,
};
use bilibi_authz::{SystemAuthentication, SystemScope};
use bilibi_database::{page_write, Db, Error, Result};
use bilibi_module_registry::{
    contributions::{Embed, EmbedContext, EMBEDS},
    Contribution, Services,
};
use bilibi_tenancy::{Authentication, Scope};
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

async fn loader_scope(db: &mut Db, auth: &Authentication) -> Result<Scope> {
    let client = db.get().await?;
    let identity = SystemScope::rehydrate(&**client, TENANT, Some("commerce-sales-load"))
        .await
        .map_err(|_| Error::Invalid)?;
    let scope = auth
        .for_system(&**client, &identity)
        .await
        .map_err(|_| Error::Invalid)?;
    db.release();
    Ok(scope)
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

async fn credential(db: &mut Db, services: &Services) -> Result<String> {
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
    let keys: BTreeSet<String> = panel.path.clone().into_iter().map(|(key, _)| key).collect();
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
    auth: &Authentication,
    manager: &Scope,
) -> Result<()> {
    let loader = loader_scope(db, auth).await?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let delivery_print =
        services.get::<DownloadService<Scope, Error>>("commerce/sales.delivery-print")?;
    let token = credential(db, services).await?;

    {
        let client = db.get().await?;
        let external_guide = registry
            .guide(&**client, &loader, "commerce.sales.external")
            .await
            .map_err(|_| Error::Invalid)?;
        let manager_guide = registry
            .guide(&**client, manager, "commerce.sales.external")
            .await
            .map_err(|_| Error::Invalid)?;
        let quotation_guide = registry
            .guide(&**client, manager, "commerce.sales.quotation")
            .await
            .map_err(|_| Error::Invalid)?;
        let body = external_guide["body"].as_str().unwrap_or("");
        check(
            body == manager_guide["body"].as_str().unwrap_or("")
                && body.contains("commerce-sales-load")
                && body.contains("commerce.sales.external.load")
                && body.contains("external_source")
                && body.contains("external_reference")
                && body.contains("external_on")
                && body.contains("commerce.sales.order.create")
                && body.contains("commerce.sales.delivery.create")
                && body.contains("commerce.sales.external.finish")
                && !quotation_guide["body"].as_str().unwrap_or("").is_empty(),
            "external source guide is registered separately from quotation guide and readable by loader and manager",
        )?;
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
            && message(&person, "external_source")
                == "A person cannot record an external source. Use the data load.",
        "a person cannot set an external source on a sales order",
    )?;

    let empty_confirmed = preview(
        db,
        plans,
        &loader,
        "commerce.sales.order.create",
        json!({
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
        empty_confirmed["valid"] == false
            && message(&empty_confirmed, "lines")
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

    let open = write(
        db,
        plans,
        &loader,
        "commerce.sales.order.create",
        json!({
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
                == 0,
        "a loader stores a confirmed order with the source mark and no confirmation event",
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

    for (who, label) in [(manager, "a person"), (&loader, "the loader")] {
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

    let draft = write(
        db,
        plans,
        &loader,
        "commerce.sales.order.create",
        json!({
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
    check(
        draft["record"]["status"] == "draft"
            && refused_master(&confirm, "status")
            && !draft_page.contains("commerce-status-fold")
            && !draft_page.contains(">Release<"),
        "a loaded draft order cannot be confirmed or released",
    )?;

    let delivery = write(
        db,
        plans,
        &loader,
        "commerce.sales.delivery.create",
        json!({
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
        "a loader can save a marked delivery, and the page hides the same actions and header action panels",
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
    for (who, label) in [(manager, "a person"), (&loader, "the loader")] {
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

    let finish_denied = preview(
        db,
        plans,
        manager,
        "commerce.sales.external.finish",
        json!({"company_id": COMPANY, "id": delivery_id, "revision": 1, "kind": "delivery"}),
    )
    .await?;
    check(
        finish_denied["valid"] == false
            && finish_denied["results"][0]["error"]["code"] == "missing_capability"
            && finish_denied["results"][0]["error"]["capability"] == "commerce.sales.external.load",
        "finishing a loaded record needs the load capability",
    )?;
    let finished_delivery = write(
        db,
        plans,
        &loader,
        "commerce.sales.external.finish",
        json!({"company_id": COMPANY, "id": delivery_id, "revision": 1, "kind": "delivery"}),
    )
    .await?;
    let finished_order = write(
        db,
        plans,
        &loader,
        "commerce.sales.external.finish",
        json!({"company_id": COMPANY, "id": open_id, "revision": 1, "kind": "order"}),
    )
    .await?;
    let finished_draft = write(
        db,
        plans,
        &loader,
        "commerce.sales.external.finish",
        json!({"company_id": COMPANY, "id": draft_id, "revision": 1, "kind": "order"}),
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

    let finish_again = preview(
        db,
        plans,
        &loader,
        "commerce.sales.external.finish",
        json!({"company_id": COMPANY, "id": open_id, "revision": 2, "kind": "order"}),
    )
    .await?;
    check(
        finish_again["valid"] == false && !message(&finish_again, "status").is_empty(),
        "finish preview refuses a record that is already finished",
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
        &loader,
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
        &loader,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "quotation_id": quote_id,
            "status": "confirmed",
        }),
    )
    .await?;
    check(
        quote_external["valid"] == false
            && !message(&quote_external, "external_source").is_empty()
            && quote_status["valid"] == false
            && !message(&quote_status, "status").is_empty(),
        "an order created from a quotation refuses external source fields and status",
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
    let finish_unmarked = preview(
        db,
        plans,
        &loader,
        "commerce.sales.external.finish",
        json!({"company_id": COMPANY, "id": plain_id, "revision": 1, "kind": "order"}),
    )
    .await?;
    check(
        finish_unmarked["valid"] == false && !message(&finish_unmarked, "status").is_empty(),
        "finish preview refuses an unmarked ordinary order",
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
