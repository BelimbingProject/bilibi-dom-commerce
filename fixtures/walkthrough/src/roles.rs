//! Exercise the reconciled roles on one ordinary member, with no owner grants.
use crate::{check, margins, write, Held, COMPANY, CORE_ADMIN, TENANT};
use bilibi_agent_api::{
    page::PageContracts,
    plans::{PlannedOperation, Plans},
};
use bilibi_authz::{
    grants::{Direct, Grants},
    Reach,
};
use bilibi_commerce_sales::{Sales, COUNTER_REVERSE, RETURNS_MANAGE, SERVICE, VIEW};
use bilibi_database::{page_write, Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::HashMap;

mod undo;

const MEMBER: i64 = 3;

/// Fires the order page's Undo sale button. `credential` must be a real session
/// token from `UserService::login` (as `duplicate.rs` does), not a label: a page
/// action commits under that session, and an unknown one flashes "Sign in again"
/// on the page and changes nothing, without failing the call.
async fn trigger_ui_undo(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    credential: &str,
    id: i64,
    reason: &str,
    undone_meanwhile: Option<(&Plans, &Scope)>,
) -> Result<(String, String)> {
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let path = HashMap::from([("id".into(), id.to_string())]);
    let query = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "order",
            scope: Some(scope),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let initial = state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Params(&query),
        })
        .await?;
    let target = format!("{COMPANY}:{id}");
    check(
        initial
            .html
            .contains(&format!(r#"name="sale" value="{target}""#)),
        "Undo sale names the company and order shown",
    )?;
    if reason.is_empty() {
        let ask = json!({"type":"ask_counter_undo", "sale":target});
        for (event, visible) in [
            (&ask, true),
            (&json!({"type":"cancel_counter_undo"}), false),
            (&ask, true),
        ] {
            let view = state
                .update(LiveRequest {
                    db,
                    scope,
                    credential,
                    input: LiveInput::Event(event),
                })
                .await?;
            check(
                view.html.contains("counter-undo-confirmation") == visible
                    && view.html.contains("counter-order-undo"),
                "A supervisor can cancel Undo and still see the original sale",
            )?;
        }
    }
    if let Some((plans, other)) = undone_meanwhile {
        let input = json!({"company_id":COMPANY,"id":id});
        write(db, plans, other, "commerce.sales.counter_sale.undo", input).await?;
    }
    let event = json!({ "type": "undo_counter_sale", "sale": target, "form[undo_reason]": reason });
    let permit = contracts.permit("commerce/sales.pages", "undo_counter_sale");
    let after = page_write::during(
        page_write::Event {
            service: "commerce/sales.pages",
            name: "undo_counter_sale".into(),
            permit,
        },
        state.update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(&event),
        }),
    )
    .await?;
    Ok((initial.html, after.html))
}

async fn refused(
    db: &mut Db,
    plans: &Plans,
    actor: &Scope,
    key: &str,
    input: Value,
    risk: &str,
) -> Result<()> {
    let steps = [PlannedOperation {
        key: key.into(),
        input,
    }];
    let preview = plans.preview(db, &Held(actor), &steps).await;
    let commit = plans.commit(db, actor, &Held(actor), &steps).await;
    check(
        matches!(preview, Ok(v) if v["results"][0]["error"]["code"] == "missing_capability")
            && matches!(commit, Err(bilibi_agent_api::Error::PlanRejected(v)) if v[0]["error"]["code"] == "missing_capability"),
        risk,
    )
}

/// A user editor can maintain the account of a member who holds Sales, and cannot maintain
/// the account of one who also holds a protected job.
async fn account_help(
    db: &mut Db,
    auth: &Authentication,
    grants: &Grants,
    admin: &Scope,
    role: &impl Fn(&str) -> Result<i64>,
    seller: i64,
) -> Result<()> {
    const HELPER: i64 = 7;
    const COLLEAGUE: i64 = 2;
    grants
        .assign_role(db, admin, HELPER, role("clerk")?, false)
        .await?;
    grants
        .assign_role(db, admin, HELPER, role("user_editor")?, true)
        .await?;
    let c = db.get().await?;
    let helper = auth
        .authenticate(&**c, TENANT, HELPER, "walkthrough".into())
        .await?;
    db.release();
    grants
        .assign_role(db, admin, COLLEAGUE, role("viewer")?, false)
        .await?;
    grants
        .assign_role(db, admin, COLLEAGUE, seller, true)
        .await?;
    let c = db.get().await?;
    let member = bilibi_authz::holds_owner_authority(&**c, &helper, COLLEAGUE).await?;
    db.release();
    check(
        !member,
        "A user editor can manage the account of a member who holds only Sales",
    )?;
    grants
        .assign_role(db, admin, COLLEAGUE, role("sales_supervisor")?, true)
        .await?;
    let c = db.get().await?;
    let approver = bilibi_authz::holds_owner_authority(&**c, &helper, COLLEAGUE).await?;
    db.release();
    check(
        approver,
        "A user editor cannot take over a Sales supervisor account",
    )?;
    grants
        .assign_role(db, admin, COLLEAGUE, role("sales_supervisor")?, false)
        .await?;
    grants
        .assign_role(db, admin, COLLEAGUE, role("tenant_owner")?, true)
        .await?;
    let c = db.get().await?;
    let protected = bilibi_authz::holds_owner_authority(&**c, &helper, COLLEAGUE).await?;
    db.release();
    grants
        .assign_role(db, admin, COLLEAGUE, role("tenant_owner")?, false)
        .await?;
    grants
        .assign_role(db, admin, COLLEAGUE, seller, false)
        .await?;
    grants
        .assign_role(db, admin, COLLEAGUE, role("viewer")?, true)
        .await?;
    grants
        .assign_role(db, admin, HELPER, role("user_editor")?, false)
        .await?;
    grants
        .assign_role(db, admin, HELPER, role("clerk")?, true)
        .await?;
    check(
        protected,
        "A user editor cannot manage the account of a member who holds Sales and Tenant Owner",
    )
}

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    plans: &Plans,
    grants: &Grants,
    admin: &Scope,
    draft: i64,
) -> Result<()> {
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let sales = services.get::<Sales>(SERVICE)?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let c = db.get().await?;
    let roles = bilibi_authz::roles::coded_roles(&**c, admin).await?;
    let role = |code: &str| {
        roles
            .iter()
            .find(|r| r.is_system && r.code == code)
            .map(|r| r.id)
            .ok_or(Error::NotFound)
    };
    let operator = auth
        .authenticate(&**c, TENANT, CORE_ADMIN, "walkthrough".into())
        .await?;
    db.release();
    grants
        .assign_role(db, admin, MEMBER, role("clerk")?, false)
        .await?;
    grants
        .assign_role(db, admin, MEMBER, role("staff")?, true)
        .await?;
    let seller = role(bilibi_core::company::SALES_ROLE)?;
    grants.assign_role(db, admin, MEMBER, seller, true).await?;
    account_help(db, &auth, grants, admin, &role, seller).await?;
    let c = db.get().await?;
    let deskless = auth
        .authenticate(&**c, TENANT, MEMBER, "walkthrough".into())
        .await?;
    db.release();
    check(
        deskless.current_company().is_none()
            && matches!(
                sales.get(db, &deskless, COMPANY, "order", draft).await,
                Err(Error::Forbidden)
            ),
        "Sales without a desk cannot read another workplace's prices",
    )?;
    grants.assign_role(db, admin, MEMBER, seller, false).await?;
    users.set_desk(db, &operator, COMPANY, MEMBER, true).await?;
    let c = db.get().await?;
    let actor = auth
        .authenticate(&**c, TENANT, MEMBER, "walkthrough".into())
        .await?;
    let held = bilibi_authz::effective_capabilities(&**c, &actor).await?;
    db.release();
    check(
        !held.iter().any(|key| key.starts_with("commerce.sales."))
            && matches!(
                sales.get(db, &actor, COMPANY, "order", draft).await,
                Err(Error::Forbidden)
            ),
        "Staff with a desk cannot read sales terms or costs",
    )?;
    let basket = json!({"company_id":COMPANY,"customer_kind":"company","customer_code":"company_002","currency_code":"MYR",
        "lines":[{"description":"  Mixed sizes  ", "quantity":"2.5","unit":"kg","unit_price":"4.00","tax_rate":"0","tax_code":"ZERO"}]});
    let post = "commerce.sales.counter_sale.post";
    refused(
        db,
        plans,
        &actor,
        post,
        basket.clone(),
        "Staff cannot post a sale that issues stock",
    )
    .await?;

    grants
        .set_direct(db, admin, MEMBER, VIEW, Some(Direct::Allow(Reach::All)))
        .await?;
    let page = margins::detail(db, services, &actor, draft).await?;
    check(
        page.contains("Fittings") && !page.contains("Document margin"),
        "Support reads the order without seeing cost or margin",
    )?;
    refused(
        db,
        plans,
        &actor,
        "commerce.sales.order.create",
        basket.clone(),
        "Support cannot commit customer orders",
    )
    .await?;
    grants.set_direct(db, admin, MEMBER, VIEW, None).await?;
    grants.assign_role(db, admin, MEMBER, seller, true).await?;
    let page = margins::detail(db, services, &actor, draft).await?;
    check(
        page.contains("MYR 20.00 · 20.00% of net sales"),
        "Sales sees margin on the same draft",
    )?;
    let (order, _) = crate::create_confirmed_order(db, plans, &actor, "PO-RET").await?;
    let task = write(db, plans, &actor, "commerce.sales.order.follow_up", json!({"record_id":order,"expected_revision":2,"assignee_user_id":MEMBER,"title":"Check the delivery date"})).await?;
    check(
        task["activity_id"].is_i64(),
        "Sales confirms and follows up the order",
    )?;
    let sale = write(db, plans, &actor, post, basket.clone()).await?;
    check(
        sale["order"]["status"] == "confirmed" && sale["order"]["facts"]["total"] == "10.00",
        "Sales posts a counter sale at the quoted total",
    )?;
    let sale_id = sale["id"].as_i64().ok_or(Error::Invalid)?;
    let page = margins::detail(db, services, &actor, sale_id).await?;
    check(
        page.contains("Mixed sizes"),
        "Sales can read the paid order",
    )?;
    check(
        !page.contains("commerce-status-fold")
            && !page.contains("order-return")
            && page.contains("counter-order-undo")
            && page.contains("Reason for undo"),
        "Sales can correct a recent sale with a reason, without cancellation or general returns",
    )?;
    let undo = "commerce.sales.counter_sale.undo";
    let target = json!({"company_id":COMPANY,"id":sale["id"]});
    let create = "commerce.sales.return.create";
    let source = json!({"company_id":COMPANY,"order_id":sale["id"]});
    refused(
        db,
        plans,
        &actor,
        create,
        source.clone(),
        "Sales cannot reserve delivered goods for return",
    )
    .await?;

    let login = users
        .login(
            db,
            "staff@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let manager = {
        let c = db.get().await?;
        auth.authenticate(&**c, TENANT, crate::MANAGER, "walkthrough".into())
            .await?
    };
    db.release();
    undo::run(db, services, plans, &actor, &manager, &basket, &login.token).await?;

    grants.assign_role(db, admin, MEMBER, seller, false).await?;
    for key in [VIEW, RETURNS_MANAGE] {
        grants
            .set_direct(db, admin, MEMBER, key, Some(Direct::Allow(Reach::All)))
            .await?;
    }
    refused(
        db,
        plans,
        &actor,
        undo,
        target.clone(),
        "Handling returns alone cannot reverse payments",
    )
    .await?;
    let page = margins::detail(db, services, &actor, sale_id).await?;
    check(
        page.contains("order-return")
            && !page.contains("counter-order-undo")
            && page.contains("Ask a Sales supervisor to undo this sale."),
        "A returns clerk can open the return from the same order without seeing Undo sale",
    )?;
    let ret = write(db, plans, &actor, create, source).await?;
    let page = margins::detail(db, services, &actor, sale_id).await?;
    check(
        !page.contains("counter-order-undo")
            && !page.contains("Ask a Sales supervisor")
            && !page.contains("already has a return"),
        "A returns clerk sees no undo notice once a counter sale already has a return",
    )?;
    refused(
        db,
        plans,
        &actor,
        undo,
        target,
        "Undo preview and commit stay authorization-first even when a return already exists",
    )
    .await?;
    grants
        .set_direct(
            db,
            admin,
            MEMBER,
            COUNTER_REVERSE,
            Some(Direct::Allow(Reach::All)),
        )
        .await?;
    let page = margins::detail(db, services, &actor, sale_id).await?;
    check(
        !page.contains("counter-order-undo")
            && !page.contains("Ask a Sales supervisor")
            && !page.contains("already has a return"),
        "A draft return hides Undo sale and any undo notice on the counter order page",
    )?;
    grants
        .set_direct(db, admin, MEMBER, COUNTER_REVERSE, None)
        .await?;
    let cancel = write(db, plans, &actor, "commerce.sales.return.transition", json!({"company_id":COMPANY,"id":ret["id"],"revision":1,"status":"cancelled","reason":"Customer kept the goods"})).await?;
    check(
        cancel["record"]["status"] == "cancelled",
        "A returns clerk can release a draft reservation without sales rights",
    )?;
    grants
        .set_direct(
            db,
            admin,
            MEMBER,
            COUNTER_REVERSE,
            Some(Direct::Allow(Reach::All)),
        )
        .await?;
    grants
        .set_direct(db, admin, MEMBER, RETURNS_MANAGE, None)
        .await?;
    let page = margins::detail(db, services, &actor, sale_id).await?;
    check(
        !page.contains("counter-order-undo"),
        "Counter reversal alone does not offer Undo sale without sales returns access",
    )?;
    for key in [VIEW, COUNTER_REVERSE] {
        grants.set_direct(db, admin, MEMBER, key, None).await?;
    }
    grants
        .assign_role(db, admin, MEMBER, role("sales_supervisor")?, true)
        .await?;
    undo::set(db, plans, &manager, undo::POLICY, "supervisors").await?;
    let (before_undo, after_undo) =
        trigger_ui_undo(db, services, &actor, &login.token, sale_id, "", None).await?;
    let reloaded = sales.get(db, &actor, COMPANY, "order", sale_id).await?;
    check(
        reloaded.undone_return_id.is_some(),
        "Sales supervisor can undo an older sale without a reason under supervisors only",
    )?;
    let undo_return_id = reloaded.undone_return_id.ok_or(Error::Invalid)?;
    let undo_return = sales
        .get(db, &actor, COMPANY, "return", undo_return_id)
        .await?;
    check(
        before_undo.contains("counter-order-undo")
            && before_undo.contains("Undo sale")
            && !after_undo.contains("counter-order-undo")
            && after_undo.contains(&format!("/commerce/sales-returns/{undo_return_id}"))
            && undo_return.status == "received",
        "A reversal specialist sees and triggers Undo sale from the order page without just_posted and receives the goods without confirmation rights",
    )?;
    undo::restore(db, plans, &manager, undo::POLICY).await?;
    undo::restore(db, plans, &manager, undo::MINUTES).await?;
    refused(
        db,
        plans,
        &actor,
        post,
        basket,
        "Reversal duties alone cannot issue a fresh sale",
    )
    .await
}
