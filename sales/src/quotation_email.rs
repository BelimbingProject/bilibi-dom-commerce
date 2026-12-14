//! Email delivery for quotations: customizable wording template, reviewed
//! `commerce.sales.quotation.send_email` safe-write operation, durable Queue
//! worker that attaches the rendered quotation PDF, and failure-ending monitor.
use crate::{
    operations::services,
    prepare,
    quotation_mail_worker::{PRINCIPAL, WORKER},
    store, Record, MANAGE, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Error, Handler, Operation, OperationClient, OperationFuture, Result, WriteHandler,
};
use bilibi_authz::SystemScope;
use bilibi_database::{Change, MutationTransaction};
use bilibi_mail::Address;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_templates::{
    Audience, Context, DefaultText, Output, Slot, Template as Wording, Value as Fact, Variable,
    CATALOGUE,
};
use bilibi_tenancy::{ReadClient, Scope};
use jiff::civil::Date;
use serde_json::{json, Value};
use std::str::FromStr;

pub(crate) const WORDING_KEY: &str = "commerce.sales.quotation_email";

const SUBJECT_LIMIT: usize = 200;
const BODY_LIMIT: usize = 16_000;

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

inventory::submit! {
    Contribution::new(
        CATALOGUE,
        WORDING_KEY,
        provenance!(),
        &Wording {
            key: WORDING_KEY,
            label: "Quotation email",
            audience: Audience::Customer,
            outputs: &[Output::PlainText],
            base_language: "en",
            slots: &[
                Slot::subject(),
                Slot {
                    id: "body",
                    label: "Message",
                    context: Context::PlainText,
                    required: true,
                    max_bytes: BODY_LIMIT,
                },
            ],
            variables: &[
                Variable::text("quotation_number", "Quotation number", "12", &["subject", "body"]),
                Variable::text("company_name", "Selling company", "Example Trading", &["subject", "body"]),
                Variable::text("customer_name", "Customer name", "Example Customer", &["subject", "body"]),
                Variable {
                    id: "valid_until",
                    label: "Valid until",
                    optional: false,
                    sample: Fact::Date(jiff::civil::date(2026, 11, 14)),
                    slots: &["body"],
                },
                Variable::text("total", "Total amount", "MYR 307.40", &["body"]),
            ],
            defaults: &[
                DefaultText {
                    language: "en",
                    version: "1",
                    slots: &[
                        ("subject", "Quotation #{{quotation_number}} from {{company_name}}"),
                        (
                            "body",
                            "Hello {{customer_name}},\n\nPlease find attached Quotation #{{quotation_number}} for {{total}}, valid until {{valid_until}}.\n\nRegards,\n{{company_name}}",
                        ),
                    ],
                },
                DefaultText {
                    language: "ms",
                    version: "1",
                    slots: &[
                        ("subject", "Sebut harga #{{quotation_number}} daripada {{company_name}}"),
                        (
                            "body",
                            "Salam sejahtera {{customer_name}},\n\nBersama-sama ini dilampirkan Sebut harga #{{quotation_number}} berjumlah {{total}}, sah sehingga {{valid_until}}.\n\nSekian, terima kasih,\n{{company_name}}",
                        ),
                    ],
                },
            ],
        },
    )
}

/// Latest mail delivery record shown on the quotation detail page.
#[derive(Clone, Debug)]
pub(crate) struct MailSummary {
    pub recipient: String,
    pub status: String,
}

pub(crate) async fn latest_mail(
    client: &dyn ReadClient,
    tenant: i64,
    company: i64,
    document_id: i64,
) -> bilibi_database::Result<Option<MailSummary>> {
    let row = client
        .query_opt(
            "SELECT recipient, status FROM commerce_sales_quotation_mail \
             WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3 \
             ORDER BY id DESC LIMIT 1",
            &[&tenant, &company, &document_id],
        )
        .await?;
    Ok(row.map(|r| MailSummary {
        recipient: r.get(0),
        status: r.get(1),
    }))
}

/// Resolve the default recipient email from the quotation's linked contact
/// person first, then falling back to the customer company or person email.
pub(crate) async fn resolve_default_recipient(
    client: &dyn ReadClient,
    scope: &Scope,
    record: &Record,
) -> bilibi_database::Result<Option<String>> {
    let customer_kind = prepare::text(&record.facts, "customer_kind");
    let customer_id = record.facts["customer_id"].as_i64().filter(|id| *id > 0);
    if let Some(contact_id) = record.facts["contact_id"].as_i64().filter(|id| *id > 0) {
        if let Ok(pid) = bilibi_person::PersonId::new(contact_id) {
            match bilibi_person::read_person(client, scope, pid).await {
                Ok(person) => {
                    if !person.restricted.iter().any(|f| f == "email")
                        && !person.masked.iter().any(|f| f == "email")
                    {
                        if customer_kind == "company" {
                            if let Some(org_id) = customer_id {
                                let row = client
                                    .query_opt(
                                        "SELECT work_email FROM person_affiliations \
                                         WHERE tenant_id=$1 AND person_id=$2 AND organisation_id=$3 \
                                           AND unlinked_at IS NULL \
                                           AND work_email IS NOT NULL \
                                           AND (effective_from IS NULL OR effective_from <= (now() AT TIME ZONE 'UTC')::date) \
                                           AND (effective_to IS NULL OR effective_to >= (now() AT TIME ZONE 'UTC')::date) \
                                         ORDER BY id DESC LIMIT 1",
                                        &[&scope.tenant(), &contact_id, &org_id],
                                    )
                                    .await?;
                                if let Some(email) = row
                                    .and_then(|r| r.get::<_, Option<String>>(0))
                                    .map(|s| s.trim().to_owned())
                                    .filter(|s| !s.is_empty())
                                {
                                    return Ok(Some(email));
                                }
                            }
                        }
                        if let Some(email) = person
                            .email
                            .as_deref()
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            return Ok(Some(email.to_owned()));
                        }
                    }
                }
                Err(bilibi_database::Error::Forbidden | bilibi_database::Error::NotFound) => {}
                Err(err) => return Err(err),
            }
        }
    }
    let Some(customer_id) = customer_id else {
        return Ok(None);
    };
    match customer_kind {
        "company" => match bilibi_company::detail(client, scope, customer_id).await {
            Ok((company, masked)) => {
                if !masked.contains("email") {
                    let email = company.email.trim();
                    if !email.is_empty() {
                        return Ok(Some(email.to_owned()));
                    }
                }
            }
            Err(bilibi_database::Error::Forbidden | bilibi_database::Error::NotFound) => {}
            Err(err) => return Err(err),
        },
        "person" => {
            if let Ok(pid) = bilibi_person::PersonId::new(customer_id) {
                match bilibi_person::read_person(client, scope, pid).await {
                    Ok(person) => {
                        if !person.restricted.iter().any(|f| f == "email")
                            && !person.masked.iter().any(|f| f == "email")
                        {
                            if let Some(email) = person
                                .email
                                .as_deref()
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                return Ok(Some(email.to_owned()));
                            }
                        }
                    }
                    Err(bilibi_database::Error::Forbidden | bilibi_database::Error::NotFound) => {}
                    Err(err) => return Err(err),
                }
            }
        }
        _ => {}
    }
    Ok(None)
}

async fn resolve_party_names(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    record: &Record,
) -> bilibi_database::Result<(String, String)> {
    let svc = services().map_err(|_| bilibi_database::Error::Internal)?;
    let company_name = match client.transaction() {
        Some(tx) => bilibi_company::identity(tx, scope, company).await?,
        None => bilibi_company::identity(client.sql_client().await?, scope, company).await?,
    }
    .map(|i| i.display_name)
    .ok_or(bilibi_database::Error::NotFound)?;

    let contact_name = prepare::text(&record.facts, "contact_name");
    let customer_name = if !contact_name.is_empty() {
        contact_name.to_owned()
    } else {
        let mut resolved = prepare::text(&record.facts, "customer_code").to_owned();
        if let Some(id) = record.facts["customer_id"].as_i64().filter(|id| *id > 0) {
            let party = match prepare::text(&record.facts, "customer_kind") {
                "company" => OrganisationId::new(id).ok().map(PartyId::Organisation),
                "person" => PersonId::new(id).ok().map(PartyId::Person),
                _ => None,
            };
            if let Some(party) = party {
                if let Ok(identity) = svc.parties.party_identity(client, scope, party).await {
                    if !identity.name.trim().is_empty() {
                        resolved = identity.name;
                    }
                }
            }
        }
        resolved
    };
    Ok((company_name, customer_name))
}

/// Build default `(to, subject, body)` for a quotation email, using the
/// registered `commerce.sales.quotation_email` wording template.
pub(crate) async fn default_email_draft(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    record: &Record,
) -> bilibi_database::Result<(String, String, String)> {
    let svc = services().map_err(|_| bilibi_database::Error::Internal)?;
    let recipient = resolve_default_recipient(client, scope, record)
        .await?
        .unwrap_or_default();
    let (company_name, customer_name) = resolve_party_names(client, scope, company, record).await?;
    let valid_until = Date::from_str(prepare::text(&record.facts, "valid_until"))
        .map_err(|_| bilibi_database::Error::Invalid)?;
    let total_str = format!(
        "{} {}",
        prepare::text(&record.facts, "currency_code"),
        prepare::text(&record.facts, "total")
    );
    let org_id = OrganisationId::new(company).map_err(|_| bilibi_database::Error::NotFound)?;
    let values = [
        ("quotation_number", Fact::Text(&record.code)),
        ("company_name", Fact::Text(&company_name)),
        ("customer_name", Fact::Text(&customer_name)),
        ("valid_until", Fact::Date(valid_until)),
        ("total", Fact::Text(&total_str)),
    ];
    let text = svc
        .templates
        .wording(
            client,
            scope,
            WORDING_KEY,
            Some(org_id),
            "en",
            (&values, &[]),
        )
        .await?;
    let subject = text["subject"].clone();
    let body = text["body"].clone();
    Ok((recipient, subject, body))
}

struct PreparedEmail {
    company: i64,
    record: Record,
    to: String,
    subject: String,
    body: String,
}

impl PreparedEmail {
    fn status_after(&self) -> &str {
        if self.record.status == "draft" {
            "sent"
        } else {
            &self.record.status
        }
    }

    fn review(&self) -> Value {
        json!({
            "company_id": self.company,
            "id": self.record.id,
            "number": self.record.code,
            "revision": self.record.revision,
            "status_before": self.record.status,
            "status_after": self.status_after(),
            "to": self.to,
            "subject": self.subject,
            "body": self.body,
            "attachment": format!("quotation-{}.pdf", self.record.code),
        })
    }
}

async fn prepare_send(c: &dyn OperationClient, scope: &Scope, v: &Value) -> Result<PreparedEmail> {
    let company = prepare::integer(v, "company_id")?;
    let id = prepare::integer(v, "id")?;
    crate::authorize(c, scope, company, MANAGE).await?;

    let company_row = c
        .query_opt(
            "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE",
            &[&scope.tenant(), &company],
        )
        .await?
        .ok_or(Error::NotFound)?;
    if company_row.get::<_, String>(0) == "archived" {
        return Err(bilibi_agent_api::invalid(
            "company_id",
            "This company is archived; nothing in it can change.",
        ));
    }

    let record = store::get(c, scope.tenant(), company, "quotation", id)
        .await?
        .ok_or(Error::NotFound)?;

    if let Some(rev) = v.get("revision").filter(|x| !x.is_null()) {
        let expected = rev
            .as_i64()
            .filter(|n| *n > 0)
            .ok_or_else(|| bilibi_agent_api::invalid("revision", "Provide a valid revision."))?;
        if expected != record.revision {
            return Err(bilibi_database::Error::Conflict.into());
        }
    }

    if !matches!(record.status.as_str(), "draft" | "sent") {
        return Err(bilibi_agent_api::invalid(
            "status",
            format!(
                "Only draft or sent quotations can be emailed. This quotation is {}.",
                record.status
            ),
        ));
    }

    let has_lines = record.facts["lines"]
        .as_array()
        .is_some_and(|lines| !lines.is_empty());
    if !has_lines {
        return Err(bilibi_agent_api::invalid(
            "lines",
            "Add at least one line before emailing this quotation.",
        ));
    }

    let valid_until = prepare::text(&record.facts, "valid_until");
    let today = prepare::today();
    if valid_until < today.as_str() {
        return Err(bilibi_agent_api::invalid(
            "valid_until",
            format!(
                "This quotation expired on {valid_until}. Update valid_until or duplicate this quotation before emailing."
            ),
        ));
    }

    let explicit_to = v
        .get("to")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let to = if let Some(addr) = explicit_to {
        addr.to_owned()
    } else {
        resolve_default_recipient(c, scope, &record)
            .await?
            .ok_or_else(|| {
                bilibi_agent_api::invalid(
                    "to",
                    "No email address is recorded on this quotation's contact or customer. Provide a recipient email address.",
                )
            })?
    };
    Address::new(None, &to)
        .map_err(|_| bilibi_agent_api::invalid("to", "Enter a valid email address."))?;

    let explicit_subject = v
        .get("subject")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let explicit_body = v
        .get("body")
        .and_then(Value::as_str)
        .map(|s| s.replace("\r\n", "\n"))
        .filter(|s| !s.trim().is_empty());

    let (default_subject, default_body) = if explicit_subject.is_none() || explicit_body.is_none() {
        let (_, subj, body) = default_email_draft(c, scope, company, &record).await?;
        (subj, body)
    } else {
        (String::new(), String::new())
    };

    let subject = explicit_subject
        .map(str::to_owned)
        .unwrap_or(default_subject);
    if subject.trim().is_empty()
        || subject.len() > SUBJECT_LIMIT
        || subject
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
    {
        return Err(bilibi_agent_api::invalid(
            "subject",
            "Enter a subject of up to 200 characters.",
        ));
    }

    let body = explicit_body.unwrap_or(default_body);
    if body.trim().is_empty() || body.len() > BODY_LIMIT {
        return Err(bilibi_agent_api::invalid(
            "body",
            "Enter a message of up to 16,000 characters.",
        ));
    }

    if let Some(tx) = c.transaction() {
        let system = SystemScope::rehydrate(tx, scope.tenant(), Some(PRINCIPAL)).await?;
        for capability in [MANAGE, VIEW] {
            bilibi_authz::authorize_system(tx, &system, capability)
                .await
                .map_err(|_| {
                    bilibi_agent_api::invalid(
                        "base",
                        "Quotation email delivery is paused in Automation access. Ask an administrator to re-enable it.",
                    )
                })?;
        }
    } else {
        let sql = c.sql_client().await?;
        let system = SystemScope::rehydrate(sql, scope.tenant(), Some(PRINCIPAL)).await?;
        for capability in [MANAGE, VIEW] {
            bilibi_authz::authorize_system(sql, &system, capability)
                .await
                .map_err(|_| {
                    bilibi_agent_api::invalid(
                        "base",
                        "Quotation email delivery is paused in Automation access. Ask an administrator to re-enable it.",
                    )
                })?;
        }
    }

    Ok(PreparedEmail {
        company,
        record,
        to,
        subject,
        body,
    })
}

pub(crate) async fn commit(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    v: &Value,
) -> Result<Value> {
    let company = prepare::integer(v, "company_id")?;
    crate::authorize(tx.sql(), scope, company, MANAGE).await?;
    bilibi_company::require_writable(tx.sql(), scope, company, true)
        .await
        .map_err(|e| match e {
            bilibi_company::WriteError::Archived => bilibi_agent_api::invalid(
                "company_id",
                "This company is archived; nothing in it can change.",
            ),
            bilibi_company::WriteError::NotFound => Error::NotFound,
            bilibi_company::WriteError::Access(error) => error.into(),
            _ => bilibi_database::Error::Internal.into(),
        })?;
    let prepared = prepare_send(tx.sql(), scope, v).await?;
    let tenant = scope.tenant();
    let user_id = scope.user();
    let impersonator_id = scope.impersonator().map(|op| op.user());

    let saved = if prepared.record.status == "draft" {
        let facts = prepared.record.facts.clone();
        let shipping = prepared.record.shipping.clone();
        let custom_fields = prepared.record.custom_fields.clone();
        let code = prepared.record.code.clone();
        let reason = format!("Emailed to {}", prepared.to);
        store::apply(
            tx,
            scope,
            company,
            "quotation",
            &code,
            Some(prepared.record),
            facts,
            shipping,
            custom_fields,
            "sent",
            &reason,
            None,
        )
        .await?
    } else {
        prepared.record
    };

    let doc_id = saved.id;
    let recipient = prepared.to.clone();
    let subject = prepared.subject.clone();
    let body = prepared.body.clone();
    let mail_id: i64 = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_one(
                        "INSERT INTO commerce_sales_quotation_mail \
                         (tenant_id, company_id, document_id, recipient, subject, body, status, requested_by_user_id, impersonator_id) \
                         VALUES ($1, $2, $3, $4, $5, $6, 'queued', $7, $8) RETURNING id",
                        &[
                            &tenant,
                            &company,
                            &doc_id,
                            &recipient,
                            &subject,
                            &body,
                            &user_id,
                            &impersonator_id,
                        ],
                    )
                    .await?;
                let id: i64 = row.get(0);
                let change = Change {
                    kind: "commerce.sales.quotation_mail".into(),
                    id,
                    old: json!({}),
                    new: json!({
                        "document_id": doc_id,
                        "recipient": recipient,
                        "subject": subject,
                        "status": "queued",
                    }),
                };
                Ok((id, vec![change]))
            })
        })
        .await?;

    let system = SystemScope::rehydrate(tx.sql(), tenant, Some(PRINCIPAL)).await?;
    let svc = services()?;
    svc.queue
        .enqueue_system_within(
            tx,
            &system,
            WORKER,
            json!({
                "company_id": company,
                "mail_id": mail_id,
            }),
        )
        .await?;

    Ok(json!({
        "id": saved.id,
        "number": saved.code,
        "mail_id": mail_id,
        "to": prepared.to,
        "subject": prepared.subject,
        "status": "queued",
        "attachment": format!("quotation-{}.pdf", saved.code),
        "record": saved.snapshot(),
    }))
}

struct SendEmailWrite;

impl WriteHandler for SendEmailWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }

    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move { Ok(prepare_send(c, s, v).await?.review().into()) })
    }

    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move { Ok(commit(tx, s, v).await?.into()) })
    }
}

fn input_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1, "description": "Internal quotation ID."},
            "revision": {"type": "integer", "minimum": 1, "nullable": true, "description": "Optional current revision for concurrency fencing."},
            "to": {"type": "string", "maxLength": 254, "nullable": true, "description": "Recipient email address. Defaults to the quotation's linked contact email, or the customer's email."},
            "subject": {"type": "string", "maxLength": SUBJECT_LIMIT, "nullable": true, "description": "Optional email subject; defaults to the commerce.sales.quotation_email template."},
            "body": {"type": "string", "maxLength": BODY_LIMIT, "nullable": true, "description": "Optional plain-text email body; defaults to the commerce.sales.quotation_email template."}
        }
    })
}

fn output_schema() -> Value {
    json!({
        "type": "object",
        "required": ["id", "number", "mail_id", "to", "subject", "status", "attachment", "record"],
        "properties": {
            "id": {"type": "integer"},
            "number": {"type": "string"},
            "mail_id": {"type": "integer"},
            "to": {"type": "string"},
            "subject": {"type": "string"},
            "status": {"type": "string", "enum": ["queued"]},
            "attachment": {"type": "string"},
            "record": {"type": "object"}
        }
    })
}

pub(crate) const OPERATION: Operation = Operation {
    key: "commerce.sales.quotation.send_email",
    title: "Email a quotation",
    summary: "Queue an email to the customer with the quotation PDF attached. Automatically marks a draft quotation as sent; allows resending an already-sent quotation.",
    keywords: &["sales", "commerce", "quotation", "quote", "email", "send", "mail", "pdf"],
    capability: MANAGE,
    input: input_schema,
    output: output_schema,
    handler: Handler::SafeWrite(&SendEmailWrite),
    channels: Channels::Every,
    step_up: &[],
};
