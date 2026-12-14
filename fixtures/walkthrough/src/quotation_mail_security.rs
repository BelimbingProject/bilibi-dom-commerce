//! Live security proofs for requester-scoped quotation email delivery:
//! 1. Revoking the requester's `commerce.sales.manage` capability before the
//!    queued job runs prevents delivery (zero new email in the dev mailbox,
//!    and the Ending monitor settles the mail row to `failed`).
//! 2. Exceeding the per-recipient/day or per-actor/hour rate limit refuses
//!    cleanly with an actionable message and queues nothing.
use crate::{check, run_until, write, Held, COMPANY, TENANT};
use bilibi_agent_api::plans::{PlannedOperation, Plans};
use bilibi_authz::{
    grants::Grants,
    roles::{Query as RoleQuery, Sort as RoleSort},
};
use bilibi_base::{
    mail::{Mailer, SERVICE as MAIL_SERVICE},
    settings::{Settings, Target},
};
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_database_pool::Pool;
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::time::Duration;

pub(crate) async fn wait_for_mail_status(
    checking: &bilibi_walkthrough_fixture::Checking,
    mail_id: i64,
    expected: &str,
) -> Result<()> {
    for _ in 0..300 {
        let row = checking
            .query_opt(
                "SELECT status FROM commerce_sales_quotation_mail WHERE tenant_id=$1 AND id=$2",
                &[&TENANT, &mail_id],
            )
            .await?;
        if let Some(row) = row {
            let status: String = row.get(0);
            if status == expected {
                return Ok(());
            }
            if status == "failed" && expected != "failed" {
                check(
                    false,
                    &format!("quotation mail {mail_id} failed unexpectedly"),
                )?;
            }
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    check(
        false,
        &format!("timed out waiting for quotation mail {mail_id} -> {expected}"),
    )
}

pub(crate) async fn preview_fields(
    plans: &Plans,
    db: &mut Db,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<(bool, Value)> {
    let review = plans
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
            eprintln!("FAILED: preview {key}: {error:?}");
            Error::Invalid
        })?;
    Ok((review["valid"] == true, review))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(
    db: &mut Db,
    pool: &Pool,
    services: &Services,
    plans: &Plans,
    boundary: &MutationBoundary,
    grants: &Grants,
    checking: &bilibi_walkthrough_fixture::Checking,
    admin: &Scope,
    manager: &Scope,
    quote_id: i64,
) -> Result<()> {
    let mailer = services.get::<Mailer>(MAIL_SERVICE)?;
    let settings = services.get::<Settings>("base/settings.store")?;
    let mailbox = mailer.dev_mailbox().ok_or(Error::Invalid)?;

    // 1. Revoking the requester's `commerce.sales.manage` before the queued job
    //    runs must cancel the job, settle the mail row to `failed`, and deliver
    //    ZERO emails to the dev mailbox.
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

    let before_revoke_entries = mailbox.entries().map_err(|_| Error::Internal)?.len();
    let queued_before_revoke = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.send_email",
        json!({
            "company_id": COMPANY,
            "id": quote_id,
            "to": "revoked-buyer@example.test",
            "subject": "Quotation before revocation",
            "body": "Should never be delivered after capability revocation."
        }),
    )
    .await?;
    let revoked_mail_id = queued_before_revoke["mail_id"]
        .as_i64()
        .ok_or(Error::Invalid)?;

    // Revoke manager's role (removing `commerce.sales.manage`) BEFORE running Queue.
    grants
        .assign_role(db, admin, manager.user(), owner_role, false)
        .await?;
    db.release();

    // Run Queue until the Ending monitor settles the cancelled job's row to `failed`.
    run_until(pool, services, async {
        wait_for_mail_status(checking, revoked_mail_id, "failed").await
    })
    .await?;

    let after_revoke_entries = mailbox.entries().map_err(|_| Error::Internal)?.len();
    check(
        after_revoke_entries == before_revoke_entries,
        "revoking requester's commerce.sales.manage before job runs prevents email delivery and settles row to failed",
    )?;

    // Restore manager's role for the remaining rate-limit proofs.
    grants
        .assign_role(db, admin, manager.user(), owner_role, true)
        .await?;
    db.release();

    // 2. Per-recipient/day rate limit (default 3):
    //    3 sends to the same recipient on the same quotation succeed; the 4th refuses cleanly.
    for attempt in 1..=3 {
        let out = write(
            db,
            plans,
            manager,
            "commerce.sales.quotation.send_email",
            json!({
                "company_id": COMPANY,
                "id": quote_id,
                "to": "rate-recipient@example.test",
                "subject": format!("Rate limit check {attempt}"),
                "body": "Testing per-recipient daily send limit."
            }),
        )
        .await?;
        check(
            out["status"] == "queued",
            &format!("send {attempt}/3 to rate-recipient@example.test queued cleanly"),
        )?;
    }

    let (valid_4th, rev_4th) = preview_fields(
        plans,
        db,
        manager,
        "commerce.sales.quotation.send_email",
        json!({
            "company_id": COMPANY,
            "id": quote_id,
            "to": "rate-recipient@example.test",
            "subject": "Rate limit check 4",
            "body": "Should be refused by per-recipient daily limit."
        }),
    )
    .await?;
    let recipient_err = rev_4th["results"][0]["error"]["fields"]["base"][0]
        .as_str()
        .unwrap_or("");
    check(
        !valid_4th && recipient_err.contains("times today"),
        &format!("4th send to same recipient on same quotation refused cleanly: {recipient_err}"),
    )?;

    // A different recipient on the same quotation is still allowed under the recipient limit.
    let (valid_other, _) = preview_fields(
        plans,
        db,
        manager,
        "commerce.sales.quotation.send_email",
        json!({
            "company_id": COMPANY,
            "id": quote_id,
            "to": "other-recipient@example.test",
            "subject": "Different recipient check",
            "body": "Should pass per-recipient limit."
        }),
    )
    .await?;
    check(
        valid_other,
        "different recipient on same quotation is not blocked by another recipient's daily limit",
    )?;

    // 3. Per-actor/hour rate limit setting (`commerce.sales.quotation_email_actor_per_hour`):
    //    lowering tenant setting to 1 refuses even a brand-new recipient cleanly.
    {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                client,
                admin.mutation_context("walkthrough.set_actor_limit"),
            )
            .await?;
        settings
            .put(
                &mut tx,
                admin,
                Target::Tenant,
                "commerce.sales.quotation_email_actor_per_hour",
                json!(1),
            )
            .await?;
        tx.commit().await?;
    }
    db.release();

    let (valid_actor, rev_actor) = preview_fields(
        plans,
        db,
        manager,
        "commerce.sales.quotation.send_email",
        json!({
            "company_id": COMPANY,
            "id": quote_id,
            "to": "other-recipient@example.test",
            "subject": "Actor hourly limit check",
            "body": "Should be refused by per-actor hourly limit."
        }),
    )
    .await?;
    let actor_err = rev_actor["results"][0]["error"]["fields"]["base"][0]
        .as_str()
        .unwrap_or("");
    check(
        !valid_actor && actor_err.contains("hourly limit"),
        &format!("exceeding per-actor hourly rate limit refuses cleanly: {actor_err}"),
    )?;

    // Clean up tenant override.
    {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                client,
                admin.mutation_context("walkthrough.clear_actor_limit"),
            )
            .await?;
        settings
            .delete(
                &mut tx,
                admin,
                Target::Tenant,
                "commerce.sales.quotation_email_actor_per_hour",
            )
            .await?;
        tx.commit().await?;
    }
    db.release();

    Ok(())
}
