//! Durable Queue worker and failure-ending monitor for quotation email delivery.
use crate::{quotation_print::QuotationPrint, MANAGE, MODULE, VIEW};
use bilibi_authz::{StandingGrant, STANDING_GRANTS};
use bilibi_database::{Change, Db, Error, MutationTransaction, Result};
use bilibi_mail::{Address, Attachment, Mailer, Message};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::OrganisationId;
use bilibi_queue::{
    Ended, Ending, EndingBinding, EndingFuture, Execution, Handler as QueueHandler, HandlerBinding,
    HandlerFuture, Outcome, Worker, ENDINGS, HANDLERS, WORKERS,
};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};
use std::sync::Arc;

pub(crate) const WORKER: &str = "commerce/sales-quotation-mail";
pub(crate) const PRINCIPAL: &str = "commerce-sales-quotation-mail";
pub(crate) const MONITOR: &str = "commerce-sales-quotation-mail-monitor";
pub(crate) const MAIL_FAIL: &str = "commerce.sales.quotation-mail.fail";
pub(crate) const SERVICE: &str = "commerce/sales.send_quotation_email";
pub(crate) const ENDING_SERVICE: &str = "commerce/sales.quotation_mail_ended";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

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
        PRINCIPAL,
        provenance!(),
        &StandingGrant {
            principal: PRINCIPAL,
            capabilities: &[MANAGE, VIEW, bilibi_company::VIEW, "admin.address.view"],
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
                Err(Error::Unauthorized | Error::Forbidden) => Outcome::Cancel("actor_refused"),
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
    expected: Option<&str>,
    new_status: &'static str,
) -> Result<bool> {
    let expected = expected.map(str::to_owned);
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_opt(
                    "SELECT status FROM commerce_sales_quotation_mail \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 FOR UPDATE",
                    &[&tenant, &company, &mail_id],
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
                "UPDATE commerce_sales_quotation_mail SET status=$4, updated_at=now() \
                 WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                &[&tenant, &company, &mail_id, &new_status],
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
        if scope.principal() != Some(PRINCIPAL) {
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

        let (document_id, recipient, subject, body) = {
            let client = db.get_mut().await?;
            let tx = execution
                .begin(client, "commerce.sales.quotation_mail_check")
                .await?;
            bilibi_company::authorize_work_target(tx.sql(), scope, company, MANAGE).await?;
            let row = tx
                .sql()
                .query_opt(
                    "SELECT document_id, recipient, subject, body, status \
                     FROM commerce_sales_quotation_mail \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
                    &[&scope.tenant(), &company, &mail_id],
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
            let Some(company) = job.args["company_id"].as_i64().filter(|n| *n > 0) else {
                return Ok(());
            };
            let Some(mail_id) = job.args["mail_id"].as_i64().filter(|n| *n > 0) else {
                return Ok(());
            };
            bilibi_company::authorize_work_target(tx.sql(), scope, company, MAIL_FAIL)
                .await
                .map_err(|_| Error::Forbidden)?;
            update_mail_status(
                tx,
                scope.tenant(),
                company,
                mail_id,
                Some("queued"),
                "failed",
            )
            .await?;
            Ok(())
        })
    }
}
