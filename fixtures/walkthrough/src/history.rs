//! Who sees the History of each sales page: an editor without the audit
//! permission, a view-only person, another company and another workspace. Reads
//! go through the operation AI connections use, which asks each page's
//! declaration exactly as the page's History panel does.
use crate::{check, create_confirmed_order, write, COMPANY, CORE_ADMIN, TENANT};
use bilibi_agent_api::{plans::Plans, Registry};
use bilibi_authz::{
    grants::{Direct, Grants},
    Reach,
};
use bilibi_commerce_sales::VIEW;
use bilibi_database::{Change, Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::{Authentication, Scope};
use serde_json::{json, Value};

/// The contractor holds no audit permission and has a desk in Company 002 too.
const EDITOR: i64 = 7;
const VIEWER: i64 = 2;
const OTHER_MANAGER: i64 = 5;
const OTHER_TENANT: i64 = 2;

/// The changes the reader sees at `page`, or `None` when refused.
async fn history(db: &mut Db, registry: &Registry, scope: &Scope, page: &str) -> Option<Value> {
    registry
        .read(
            db,
            scope,
            "base.audit_views.record.history",
            &json!({ "page": page }),
        )
        .await
        .ok()
        .map(|answer| answer["result"]["changes"].clone())
}

fn says(changes: &Option<Value>, text: &str) -> bool {
    changes
        .as_ref()
        .is_some_and(|changes| changes.to_string().contains(text))
}

async fn scope(db: &mut Db, auth: &Authentication, tenant: i64, user: i64) -> Result<Scope> {
    let client = db.get().await?;
    let scope = auth
        .authenticate(&**client, tenant, user, "walkthrough".into())
        .await?;
    db.release();
    Ok(scope)
}

fn id(value: &Value) -> Result<i64> {
    value["id"].as_i64().ok_or(Error::Invalid)
}

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    plans: &Plans,
    manager: &Scope,
    grants: &Grants,
    admin: &Scope,
) -> Result<()> {
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let c = db.get().await?;
    let roles = bilibi_authz::roles::coded_roles(&**c, admin).await?;
    db.release();
    let role = |code: &str| {
        roles
            .iter()
            .find(|r| r.is_system && r.code == code)
            .map(|r| r.id)
            .ok_or(Error::NotFound)
    };
    let seller = role(bilibi_core::company::SALES_ROLE)?;
    let supervisor = role("sales_supervisor")?;
    let operator = scope(db, &auth, TENANT, CORE_ADMIN).await?;
    for user in [EDITOR, VIEWER] {
        users.set_desk(db, &operator, COMPANY, user, true).await?;
    }
    grants.assign_role(db, admin, EDITOR, seller, true).await?;
    grants
        .set_direct(db, admin, VIEWER, VIEW, Some(Direct::Allow(Reach::All)))
        .await?;

    // One edit on every page, by the manager.
    let line = json!({"description":"History line","quantity":"2","unit":"pcs","unit_price":"3.00","tax_code":"ZERO","tax_rate":"0"});
    let quotation = id(&write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.create",
        json!({"company_id":COMPANY,"customer_kind":"company","customer_code":"company_002","currency_code":"MYR","reference":"HIS-1","valid_until":"2999-12-31","lines":[line]}),
    )
    .await?)?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.update",
        json!({"company_id":COMPANY,"id":quotation,"revision":1,"reference":"HIS-2"}),
    )
    .await?;
    let (order, _) = create_confirmed_order(db, plans, manager, "HIS-ORDER").await?;
    let delivery = id(&write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.create",
        json!({"company_id":COMPANY,"order_id":order,"lines":[{"order_line_number":1,"quantity":"4"}]}),
    )
    .await?)?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.transition",
        json!({"company_id":COMPANY,"id":delivery,"revision":1,"status":"delivered"}),
    )
    .await?;
    let returned = id(&write(
        db,
        plans,
        manager,
        "commerce.sales.return.create",
        json!({"company_id":COMPANY,"order_id":order}),
    )
    .await?)?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.return.transition",
        json!({"company_id":COMPANY,"id":returned,"revision":1,"status":"cancelled","reason":"Kept"}),
    )
    .await?;
    let sale = id(&write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        json!({"company_id":COMPANY,"customer_kind":"company","customer_code":"company_002","currency_code":"MYR","lines":[line]}),
    )
    .await?)?;

    let term = json!({"company_id":COMPANY,"code":"HIS","description":"First wording"});
    write(db, plans, manager, "commerce.sales.incoterm.save", term).await?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.incoterm.save",
        json!({"company_id":COMPANY,"code":"HIS","description":"Second wording"}),
    )
    .await?;
    let payment = id(&write(
        db,
        plans,
        manager,
        "commerce.sales.payment_term.create",
        json!({"company_id":COMPANY,"code":"HIS30","description":"Thirty days","rule_kind":"net_days","net_days":30}),
    )
    .await?)?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.payment_term.update",
        json!({"company_id":COMPANY,"id":payment,"revision":1,"description":"One month"}),
    )
    .await?;
    let group = id(&write(
        db,
        plans,
        manager,
        "commerce.sales.customer_group.create",
        json!({"company_id":COMPANY,"code":"HISG","name":"History buyers"}),
    )
    .await?)?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.customer_group.update",
        json!({"company_id":COMPANY,"id":group,"revision":1,"name":"History members"}),
    )
    .await?;
    let member = write(
        db,
        plans,
        manager,
        "commerce.sales.customer_group.assign",
        json!({"company_id":COMPANY,"group_id":group,"customer_kind":"company","customer_code":"company_002"}),
    )
    .await?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.customer_group.remove_member",
        json!({"company_id":COMPANY,"group_id":group,"customer_kind":"company","customer_id":member["customer_id"]}),
    )
    .await?;
    let product = id(&write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({"code":"HIS-P","name":"History gadget","kind":"goods","base_unit":"pcs"}),
    )
    .await?)?;
    let tier = id(&write(
        db,
        plans,
        manager,
        "commerce.sales.price_tier.create",
        json!({"company_id":COMPANY,"target_kind":"group","group_id":group,"product_id":product,"currency_code":"MYR","unit_price":"5.00"}),
    )
    .await?)?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.price_tier.update",
        json!({"company_id":COMPANY,"id":tier,"revision":1,"unit_price":"6.00"}),
    )
    .await?;

    // Another company's term, in the same audit kind.
    {
        let client = db.get_mut().await?;
        let other: i64 = client
            .query_one(
                "INSERT INTO commerce_sales_incoterms(tenant_id,company_id,code,description,active,revision) \
                 VALUES($1,2,'ELSE','Elsewhere',true,1) RETURNING id",
                &[&TENANT],
            )
            .await?
            .get(0);
        let mut tx = boundary
            .begin(client, manager.mutation_context("walkthrough.history"))
            .await?;
        tx.mutate(move |_| {
            Box::pin(async move {
                Ok((
                    (),
                    vec![Change {
                        kind: "commerce.sales.incoterm".into(),
                        id: other,
                        old: json!({"code":"ELSE","description":"Before elsewhere"}),
                        new: json!({"code":"ELSE","description":"Elsewhere"}),
                    }],
                ))
            })
        })
        .await?;
        tx.commit().await?;
        db.release();
    }

    let editor = scope(db, &auth, TENANT, EDITOR).await?;
    let viewer = scope(db, &auth, TENANT, VIEWER).await?;
    let c = db.get().await?;
    let audits = bilibi_authz::effective_capabilities(&**c, &editor)
        .await?
        .iter()
        .any(|key| *key == "admin.audit.log.list");
    db.release();
    check(!audits, "the History editor holds no audit permission")?;

    let pages = [
        (format!("/commerce/quotations/{quotation}"), "HIS-2"),
        (format!("/commerce/sales-orders/{order}"), "confirmed"),
        (format!("/commerce/delivery-orders/{delivery}"), "delivered"),
        ("/commerce/incoterms?company=1".into(), "Second wording"),
        ("/commerce/payment-terms?company=1".into(), "One month"),
        (
            "/commerce/customer-prices?company=1".into(),
            "History members",
        ),
    ];
    for (page, expected) in &pages {
        let seen = history(db, &registry, &editor, page).await;
        check(
            says(&seen, expected) && !says(&seen, "Revision"),
            &format!("an editor without the audit permission reads the History of {page}"),
        )?;
        let seen = history(db, &registry, &viewer, page).await;
        check(
            seen.is_none(),
            &format!("a view-only person is refused the History of {page}"),
        )?;
    }
    let prices = history(
        db,
        &registry,
        &editor,
        "/commerce/customer-prices?company=1",
    )
    .await;
    check(
        says(&prices, "Price tier") && says(&prices, "HISG") && says(&prices, "Group member"),
        "price History names the tier and keeps a removed member",
    )?;
    let prices = history(
        db,
        &registry,
        manager,
        "/commerce/customer-prices?company=1",
    )
    .await;
    check(
        says(&prices, "Price tier · History gadget · HISG"),
        "a price tier is headed by its product and group",
    )?;
    let ret = format!("/commerce/sales-returns/{returned}");
    check(
        history(db, &registry, &editor, &ret).await.is_none(),
        "a seller who cannot edit returns has no return History",
    )?;
    let counter = format!("/commerce/sales-orders/{sale}");
    grants.assign_role(db, admin, EDITOR, seller, false).await?;
    grants
        .assign_role(db, admin, EDITOR, supervisor, true)
        .await?;
    let supervising = scope(db, &auth, TENANT, EDITOR).await?;
    check(
        says(
            &history(db, &registry, &supervising, &ret).await,
            "cancelled",
        ),
        "a Sales supervisor reads the History of a return",
    )?;
    check(
        history(
            db,
            &registry,
            &supervising,
            &format!("/commerce/sales-orders/{order}"),
        )
        .await
        .is_none(),
        "a supervisor has no History on an order they cannot edit",
    )?;
    check(
        history(db, &registry, &supervising, &counter)
            .await
            .is_some(),
        "a supervisor who can undo a counter sale reads that order's History",
    )?;
    grants
        .assign_role(db, admin, EDITOR, supervisor, false)
        .await?;
    let revoked = scope(db, &auth, TENANT, EDITOR).await?;
    check(
        history(db, &registry, &revoked, &pages[0].0)
            .await
            .is_none(),
        "History closes when the edit permission goes",
    )?;
    grants.assign_role(db, admin, EDITOR, seller, true).await?;
    let editor = scope(db, &auth, TENANT, EDITOR).await?;

    let elsewhere_terms = "/commerce/incoterms?company=2";
    check(
        says(
            &history(db, &registry, &editor, elsewhere_terms).await,
            "Elsewhere",
        ),
        "an editor at Company 002 reads that company's Incoterms History",
    )?;
    users.set_desk(db, &operator, 2, EDITOR, false).await?;
    let editor = scope(db, &auth, TENANT, EDITOR).await?;
    check(
        !says(
            &history(db, &registry, &editor, elsewhere_terms).await,
            "Elsewhere",
        ),
        "without a desk there, asking for Company 002 lists none of its changes",
    )?;

    // Quotations of a company the editor no longer works in, and of another workspace.
    let client = db.get().await?;
    client
        .execute(
            "INSERT INTO commerce_sales_documents(tenant_id,company_id,kind,number,status,facts) \
             VALUES($1,2,'quotation',999999,'draft','{}'::jsonb),($2,100,'quotation',999999,'draft','{}'::jsonb)",
            &[&TENANT, &OTHER_TENANT],
        )
        .await?;
    let elsewhere: Vec<i64> = client
        .query(
            "SELECT id FROM commerce_sales_documents WHERE number=999999 ORDER BY tenant_id",
            &[],
        )
        .await?
        .iter()
        .map(|row| row.get(0))
        .collect();
    // Full sales rights in the other workspace, so only the workspace refuses.
    client
        .batch_execute(
            "INSERT INTO role_capabilities(tenant_id,role_id,capability) \
             VALUES(2,5,'commerce.sales.view'),(2,5,'commerce.sales.manage') ON CONFLICT DO NOTHING; \
             INSERT INTO principal_roles(tenant_id,user_id,role_id) VALUES(2,5,5) ON CONFLICT DO NOTHING",
        )
        .await?;
    db.release();
    for document in &elsewhere {
        let page = format!("/commerce/quotations/{document}");
        check(
            history(db, &registry, &editor, &page).await.is_none(),
            &format!("an editor is refused {page}, outside their company or workspace"),
        )?;
    }
    let foreign = scope(db, &auth, OTHER_TENANT, OTHER_MANAGER).await?;
    check(
        history(db, &registry, &foreign, &pages[0].0)
            .await
            .is_none(),
        "another workspace is refused this workspace's quotation",
    )?;

    // A record another system is the master of has nothing to edit.
    let client = db.get().await?;
    let loaded: i64 = client
        .query_one(
            "INSERT INTO commerce_sales_documents(tenant_id,company_id,kind,number,status,facts,external_source,external_reference,external_on) \
             VALUES($1,$2,'order',999998,'confirmed','{}'::jsonb,'walkthrough','X1',CURRENT_DATE) RETURNING id",
            &[&TENANT, &COMPANY],
        )
        .await?
        .get(0);
    db.release();
    check(
        history(
            db,
            &registry,
            &editor,
            &format!("/commerce/sales-orders/{loaded}"),
        )
        .await
        .is_none(),
        "an order kept by another system has no History for a seller",
    )?;
    grants.set_direct(db, admin, VIEWER, VIEW, None).await?;
    grants.assign_role(db, admin, EDITOR, seller, false).await?;
    Ok(())
}
