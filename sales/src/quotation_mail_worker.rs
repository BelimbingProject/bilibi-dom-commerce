//! Durable Queue worker, rate-limit settings, and failure-ending monitor for
//! quotation email delivery.
use crate::{operations::services, quotation_print::QuotationPrint, MANAGE, MODULE, VIEW};
use bilibi_agent_api::OperationClient;
use bilibi_authz::{StandingGrant, STANDING_GRANTS};
use bilibi_database::{Change, Db, Error, MutationTransaction, Result};
use bilibi_mail::{Address, Attachment, Mailer, Message};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::OrganisationId;
use bilibi_queue::{
    Ended, Ending, EndingBinding, EndingFuture, Execution, Handler as QueueHandler, HandlerBinding,
    HandlerFuture, Outcome, Worker, ENDINGS, HANDLERS, WORKERS,
};
use bilibi_settings::{Definition, Editor, ScopeKind, Setting, Target, ValueType, DEFINITIONS};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) const WORKER: &str = "commerce/sales-quotation-mail";
pub(crate) const MONITOR: &str = "commerce-sales-quotation-mail-monitor";
pub(crate) const MAIL_FAIL: &str = "commerce.sales.quotation-mail.fail";
pub(crate) const SERVICE: &str = "commerce/sales.send_quotation_email";
pub(crate) const ENDING_SERVICE: &str = "commerce/sales.quotation_mail_ended";

/// Most quotation emails one person may send in an hour.
pub const ACTOR_PER_HOUR: &str = "commerce.sales.quotation_email_actor_per_hour";
/// Most emails about one quotation to one recipient address in a day.
pub const RECIPIENT_PER_DAY: &str = "commerce.sales.quotation_email_recipient_per_day";
/// Most quotation emails the whole workspace may send in an hour.
pub const TENANT_PER_HOUR: &str = "commerce.sales.quotation_email_tenant_per_hour";

const DEFAULT_ACTOR_PER_HOUR: i64 = 20;
const DEFAULT_RECIPIENT_PER_DAY: i64 = 3;
const DEFAULT_TENANT_PER_HOUR: i64 = 200;

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

macro_rules! rate_limit_setting {
    ($key:expr, $default:expr, $label:expr, $help:expr) => {
        inventory::submit! {
            Contribution::new(
                DEFINITIONS,
                $key,
                provenance!(),
                &Setting::Definition(Definition {
                    value_type: ValueType::Integer,
                    scopes: &[ScopeKind::Global, ScopeKind::Tenant],
                    default: || json!($default),
                    nullable: false,
                    encrypted: false,
                    minimum: Some(1.0),
                    maximum: Some(10_000.0),
                    validator: None,
                    editor: Some(Editor {
                        group: "Commerce",
                        label: $label,
                        help: $help,
                        capability: None,
                        reveal_duration_ms: 5_000,
                    }),
                }),
            )
        }
    };
}

rate_limit_setting!(
    ACTOR_PER_HOUR,
    DEFAULT_ACTOR_PER_HOUR,
    "Quotation emails per person an hour",
    "The most quotation emails one person may send in an hour."
);
rate_limit_setting!(
    RECIPIENT_PER_DAY,
    DEFAULT_RECIPIENT_PER_DAY,
    "Quotation emails to one recipient a day",
    "The most emails about the same quotation to the same recipient address in a day."
);
rate_limit_setting!(
    TENANT_PER_HOUR,
    DEFAULT_TENANT_PER_HOUR,
    "Quotation emails per workspace an hour",
    "The most quotation emails the whole workspace may send in an hour."
);

fn worker_args(value: Value) -> Result<Value> {
    if value.as_object().is_some_and(|v| v.len() == 2)
        && value["company_id"].as_i64().is_some_and(|v| v > 0)
        && value["mail_id"].as_i64().is_some_and(|v| v > 0)
    {
        Ok(value)
    } else {
        Err(Error::Invalid)
    }
}

inventory::submit! {
    Contribution::new(
        WORKERS,
        WORKER,
        provenance!(),
        &Worker {
            max_attempts: 5,
            validate: worker_args,
        },
    )
}
inventory::submit! {
    Contribution::new(
        HANDLERS,
        WORKER,
        provenance!(),
        &HandlerBinding {
            service: SERVICE,
            capability: MANAGE,
        },
    )
}
inventory::submit! {
    Contribution::new(
        ENDINGS,
        WORKER,
        provenance!(),
        &EndingBinding {
            service: ENDING_SERVICE,
            principal: MONITOR,
            capability: MAIL_FAIL,
        },
    )
}
inventory::submit! {
    Contribution::new(
        STANDING_GRANTS,
        MONITOR,
        provenance!(),
        &StandingGrant {
            principal: MONITOR,
            capabilities: &[MAIL_FAIL],
        },
    )
}

async fn read_limit(
    c: &dyn OperationClient,
    scope: &Scope,
    key: &str,
    default: i64,
) -> bilibi_agent_api::Result<i64> {
    let svc = services()?;
    Ok(svc
        .settings
        .get(c, scope, Target::Tenant, key)
        .await?
        .value
        .as_i64()
        .unwrap_or(default))
}

/// Enforces per-person/hour, per-recipient-and-quotation/day, and
/// per-workspace/hour send limits. When `lock` is true (commit path), acquires
/// a tenant-wide advisory transaction lock so concurrent sends across companies
/// cannot slip past the configured caps.
pub(crate) async fn check_rate_limits(
    c: &dyn OperationClient,
    scope: &Scope,
    document_id: i64,
    recipient: &str,
    lock: bool,
) -> bilibi_agent_api::Result<()> {
    let actor_max = read_limit(c, scope, ACTOR_PER_HOUR, DEFAULT_ACTOR_PER_HOUR).await?;
    let pair_max = read_limit(c, scope, RECIPIENT_PER_DAY, DEFAULT_RECIPIENT_PER_DAY).await?;
    let tenant_max = read_limit(c, scope, TENANT_PER_HOUR, DEFAULT_TENANT_PER_HOUR).await?;

    let tenant = scope.tenant();
    let actor = scope.user();
    let recipient_lc = recipient.to_ascii_lowercase();

    if lock {
        if let Some(tx) = c.transaction() {
            tx.execute(
                "SELECT pg_advisory_xact_lock(hashtextextended('commerce.sales.quotation_email:' || $1::bigint::text, 0))",
                &[&tenant],
            )
            .await
            .map_err(Error::from)?;
        }
    }

    let counts = c
        .query_opt(
            "SELECT
               (SELECT count(*) FROM commerce_sales_quotation_mail
                WHERE tenant_id=$1 AND requested_by_user_id=$2
                  AND created_at > now() - interval '1 hour'
                  AND status IN ('queued', 'sending', 'sent')),
               (SELECT count(*) FROM commerce_sales_quotation_mail
                WHERE tenant_id=$1 AND document_id=$3 AND lower(recipient)=$4
                  AND created_at > now() - interval '1 day'
                  AND status IN ('queued', 'sending', 'sent')),
               (SELECT count(*) FROM commerce_sales_quotation_mail
                WHERE tenant_id=$1
                  AND created_at > now() - interval '1 hour'
                  AND status IN ('queued', 'sending', 'sent'))",
            &[&tenant, &actor, &document_id, &recipient_lc],
        )
        .await?
        .ok_or(Error::Internal)?;
    let (by_actor, by_pair, by_tenant): (i64, i64, i64) =
        (counts.get(0), counts.get(1), counts.get(2));

    if by_actor >= actor_max {
        return Err(bilibi_agent_api::invalid(
            "base",
            format!(
                "You have reached the hourly limit of {actor_max} quotation emails. Try again later."
            ),
        ));
    }
    if by_pair >= pair_max {
        return Err(bilibi_agent_api::invalid(
            "base",
            format!(
                "This quotation has already been emailed to {recipient} {pair_max} times today. Try again tomorrow."
            ),
        ));
    }
    if by_tenant >= tenant_max {
        return Err(bilibi_agent_api::invalid(
            "base",
            format!(
                "This workspace has reached the hourly limit of {tenant_max} quotation emails. Try again later."
            ),
        ));
    }
    Ok(())
}

pub(crate) struct SendQuotationEmail {
    pub printer: Arc<QuotationPrint>,
    pub mailer: Arc<Mailer>,
}

impl QueueHandler for SendQuotationEmail {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(async move {
            match self.run(db, execution, args).await {
                Ok(()) => Outcome::Completed,
                Err(Error::Unauthorized | Error::Forbidden | Error::NotFound) => {
                    Outcome::Cancel("actor_refused")
                }
                Err(_) => Outcome::Retry("quotation_mail_failed"),
            }
        })
    }
}

async fn update_mail_status(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company: i64,
    mail_id: i64,
    requested_by: i64,
    expected: Option<&str>,
    new_status: &'static str,
) -> Result<bool> {
    let expected = expected.map(str::to_owned);
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_opt(
                    "SELECT status FROM commerce_sales_quotation_mail \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND requested_by_user_id=$4 \
                     FOR UPDATE",
                    &[&tenant, &company, &mail_id, &requested_by],
                )
                .await?;
            let Some(row) = row else {
                return Ok((false, Vec::new()));
            };
            let current: String = row.get(0);
            if let Some(exp) = &expected {
                if current != *exp {
                    return Ok((false, Vec::new()));
                }
            }
            sql.execute(
                "UPDATE commerce_sales_quotation_mail SET status=$5, updated_at=now() \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND requested_by_user_id=$4",
                &[&tenant, &company, &mail_id, &requested_by, &new_status],
            )
            .await?;
            Ok((
                true,
                vec![Change {
                    kind: "commerce.sales.quotation_mail".into(),
                    id: mail_id,
                    old: json!({"status": current}),
                    new: json!({"status": new_status}),
                }],
            ))
        })
    })
    .await
}

impl SendQuotationEmail {
    async fn run(&self, db: &mut Db, execution: &Execution, args: Value) -> Result<()> {
        let scope = execution.scope().ok_or(Error::Unauthorized)?;
        if scope.principal().is_some() {
            return Err(Error::Unauthorized);
        }
        let company = args["company_id"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or(Error::Invalid)?;
        let mail_id = args["mail_id"]
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or(Error::Invalid)?;
        let actor = scope.user();

        let (document_id, recipient, subject, body) = {
            let client = db.get_mut().await?;
            let tx = execution
                .begin(client, "commerce.sales.quotation_mail_check")
                .await?;
            bilibi_company::authorize_work_target(tx.sql(), scope, company, MANAGE).await?;
            bilibi_company::authorize_work_target(tx.sql(), scope, company, VIEW).await?;
            let row = tx
                .sql()
                .query_opt(
                    "SELECT document_id, recipient, subject, body, status \
                     FROM commerce_sales_quotation_mail \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND requested_by_user_id=$4",
                    &[&scope.tenant(), &company, &mail_id, &actor],
                )
                .await?
                .ok_or(Error::NotFound)?;
            let status: String = row.get(4);
            if status != "queued" {
                tx.commit().await?;
                return Ok(());
            }
            let data = (
                row.get::<_, i64>(0),
                row.get::<_, String>(1),
                row.get::<_, String>(2),
                row.get::<_, String>(3),
            );
            tx.commit().await?;
            data
        };

        // Render PDF under the requester's own live scope so company and field
        // visibility match what the requester is allowed to see.
        let org_id = OrganisationId::new(company).map_err(|_| Error::NotFound)?;
        let pdf = self
            .printer
            .render_pdf(db, scope, org_id, document_id)
            .await?;

        let address = Address::new(None, &recipient).map_err(|_| Error::Invalid)?;
        let mut message = Message::text(address, &subject, &body);
        message.attachments.push(Attachment {
            filename: pdf.filename,
            content_type: "application/pdf".into(),
            bytes: pdf.bytes,
        });

        if let Err(bilibi_mail::Error::Config(_) | bilibi_mail::Error::Invalid) =
            self.mailer.ready(db).await
        {
            let client = db.get_mut().await?;
            let mut tx = execution
                .begin(client, "commerce.sales.quotation_mail_failed")
                .await?;
            bilibi_company::authorize_work_target(tx.sql(), scope, company, MANAGE).await?;
            update_mail_status(
                &mut tx,
                scope.tenant(),
                company,
                mail_id,
                actor,
                Some("queued"),
                "failed",
            )
            .await?;
            tx.commit().await?;
            return Ok(());
        }

        // Claim the external effect before SMTP so a crash after delivery never
        // causes Queue to send the same message twice.
        let claimed = {
            let client = db.get_mut().await?;
            let mut tx = execution
                .begin(client, "commerce.sales.quotation_mail_sending")
                .await?;
            bilibi_company::authorize_work_target(tx.sql(), scope, company, MANAGE).await?;
            let ok = update_mail_status(
                &mut tx,
                scope.tenant(),
                company,
                mail_id,
                actor,
                Some("queued"),
                "sending",
            )
            .await?;
            tx.commit().await?;
            ok
        };
        if !claimed {
            return Ok(());
        }

        let final_status = match self.mailer.deliver_for(db, scope.tenant(), &message).await {
            Ok(_) => "sent",
            Err(bilibi_mail::Error::Invalid | bilibi_mail::Error::Config(_)) => "failed",
            Err(_) => return Ok(()),
        };

        let client = db.get_mut().await?;
        let mut tx = execution
            .begin(client, "commerce.sales.quotation_mail_sent")
            .await?;
        bilibi_company::authorize_work_target(tx.sql(), scope, company, MANAGE).await?;
        update_mail_status(
            &mut tx,
            scope.tenant(),
            company,
            mail_id,
            actor,
            None,
            final_status,
        )
        .await?;
        tx.commit().await?;
        Ok(())
    }
}

pub(crate) struct QuotationMailEnded;

impl Ending for QuotationMailEnded {
    fn ended<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        job: &'a Ended,
    ) -> EndingFuture<'a> {
        Box::pin(async move {
            if scope.principal() != Some(MONITOR) {
                return Err(Error::Forbidden);
            }
            let Some(company) = job.args["company_id"].as_i64().filter(|n| *n > 0) else {
                return Ok(());
            };
            let Some(mail_id) = job.args["mail_id"].as_i64().filter(|n| *n > 0) else {
                return Ok(());
            };
            bilibi_company::authorize_work_target(tx.sql(), scope, company, MAIL_FAIL)
                .await
                .map_err(|_| Error::Forbidden)?;
            let tenant = scope.tenant();
            let job_id = job.job_id;
            if tx
                .sql()
                .query_opt(
                    "SELECT 1 FROM commerce_sales_quotation_mail \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND job_id=$4 AND status='queued' \
                     FOR UPDATE",
                    &[&tenant, &company, &mail_id, &job_id],
                )
                .await?
                .is_none()
            {
                return Ok(());
            }
            tx.mutate(move |sql| {
                Box::pin(async move {
                    sql.execute(
                        "UPDATE commerce_sales_quotation_mail SET status='failed', updated_at=now() \
                         WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND job_id=$4 AND status='queued'",
                        &[&tenant, &company, &mail_id, &job_id],
                    )
                    .await?;
                    Ok((
                        (),
                        vec![Change {
                            kind: "commerce.sales.quotation_mail".into(),
                            id: mail_id,
                            old: json!({"status": "queued"}),
                            new: json!({"status": "failed", "job_id": job_id}),
                        }],
                    ))
                })
            })
            .await?;
            Ok(())
        })
    }
}
