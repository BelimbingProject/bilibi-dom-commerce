//! End-to-end live proof for quotation default print template (`/commerce/quotations/{id}/pdf`,
//! tenant template override via `base.templates.print.publish`), quotation email delivery
//! (`commerce.sales.quotation.send_email`, `Sales::send_quotation_email`, durable queue worker,
//! dev mailbox PDF attachment verification, draft -> sent transition & sent resend),
//! manual status wording (`Mark as sent` vs `Send email`), UI live actions, and security refusals.
use crate::{
    check,
    quotation_mail_security::{preview_fields, wait_for_mail_status},
    run_until, write, Held, COMPANY, TENANT,
};
use bilibi_agent_api::{
    page::PageContracts,
    plans::{PlannedOperation, Plans},
    Registry,
};
use bilibi_base::mail::{parse as parse_mail, Mailer, SERVICE as MAIL_SERVICE};
use bilibi_commerce_sales::Sales;
use bilibi_database::{page_write, Db, Error, MutationBoundary, Result};
use bilibi_database_pool::Pool;
use bilibi_module_registry::Services;
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::{
    download::{DownloadRequest, DownloadService},
    page::{LiveInput, LiveRequest, PageRequest, PageService},
};
use serde_json::json;
use std::collections::HashMap;

pub(crate) async fn download_quotation_pdf(
    download: &DownloadService<Scope, Error>,
    db: &mut Db,
    scope: &Scope,
    id: i64,
) -> Result<bilibi_ui::download::FileBody> {
    let path = HashMap::from([("id".into(), id.to_string())]);
    let query = HashMap::new();
    download
        .0
        .serve(DownloadRequest {
            operation: "quotation_pdf",
            scope,
            path: &path,
            query: &query,
            db,
        })
        .await
}

/// The words a PDF prints; a narrow column wraps, so line breaks are spaces.
pub(crate) fn printed_words(pdf: &[u8]) -> Result<String> {
    let printed = std::process::Command::new("pdftotext")
        .args(["-", "-"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            std::io::Write::write_all(
                &mut child.stdin.take().expect("pdftotext reads stdin"),
                pdf,
            )?;
            child.wait_with_output()
        })
        .map_err(|_| Error::Internal)?;
    if !printed.status.success() {
        return Err(Error::Internal);
    }
    Ok(String::from_utf8_lossy(&printed.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" "))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(
    db: &mut Db,
    pool: &Pool,
    services: &Services,
    registry: &Registry,
    plans: &Plans,
    sales: &Sales,
    boundary: &MutationBoundary,
    grants: &bilibi_authz::grants::Grants,
    checking: &bilibi_walkthrough_fixture::Checking,
    auth: &Authentication,
    admin: &Scope,
    manager: &Scope,
    outsider: &Scope,
) -> Result<()> {
    let download =
        services.get::<DownloadService<Scope, Error>>("commerce/sales.quotation-print")?;
    let mailer = services.get::<Mailer>(MAIL_SERVICE)?;
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let login = users
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let credential = login.token;

    // 1. Describe and guide wording clearly distinguish manual transition vs Send email.
    {
        let client = db.get().await?;
        let transition_desc = registry
            .describe(&**client, manager, "commerce.sales.quotation.transition")
            .await
            .map_err(|_| Error::Invalid)?;
        let summary = transition_desc["summary"].as_str().unwrap_or("");
        let status_desc = transition_desc["input"]["properties"]["status"]["description"]
            .as_str()
            .unwrap_or("");
        check(
            summary.contains("does NOT email")
                && summary.contains("commerce.sales.quotation.send_email")
                && status_desc.contains("does NOT email"),
            "describe quotation.transition explains it only updates status and points to send_email",
        )?;

        let send_desc = registry
            .describe(&**client, manager, "commerce.sales.quotation.send_email")
            .await
            .map_err(|_| Error::Invalid)?;
        check(
            send_desc["input"]["properties"]["to"]["type"] == "string"
                && send_desc["output"]["properties"]["mail_id"]["type"] == "integer",
            "describe quotation.send_email exposes expected input and output schemas",
        )?;

        let guide = registry
            .guide(&**client, manager, "commerce.sales.quotation")
            .await
            .map_err(|_| Error::Invalid)?;
        let body = guide["body"].as_str().unwrap_or("");
        check(
            body.contains("commerce.sales.quotation.send_email")
                && body.contains("does NOT send an email")
                && body.contains("/commerce/quotations/{id}/pdf"),
            "QUOTATION_GUIDE documents send_email, PDF route, and manual transition distinction",
        )?;
    }
    db.release();

    // 2. Prepare a customer contact person with a known email address affiliated with company_002.
    let company_2_id: i64 = checking
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=$1 AND code='company_002' AND deleted_at IS NULL",
            &[&TENANT],
        )
        .await?
        .get(0);
    let contact_created = write(
        db,
        plans,
        manager,
        "core.affiliation.contact.create",
        json!({
            "name": "Buyer Contact",
            "organisation_id": company_2_id,
            "work_email": "buyer-contact@example.test"
        }),
    )
    .await?;
    let contact_id = contact_created["person"]["id"]
        .as_i64()
        .or_else(|| contact_created["affiliation"]["person_id"].as_i64())
        .or_else(|| contact_created["person_id"].as_i64())
        .ok_or_else(|| {
            eprintln!("unexpected contact_created payload: {contact_created}");
            Error::Invalid
        })?;
    // Ensure company_002 has no email of its own so we can also test missing-email refusal cleanly.
    checking
        .execute(
            "UPDATE companies SET email = '' WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &company_2_id],
        )
        .await?;

    // 3. Create a draft quotation with contact, reference, and lines.
    let created = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "contact_id": contact_id,
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "reference": "QUOTE-MAIL-PROOF-1",
            "lines": [
                {
                    "description": "Precision Valve Assembly",
                    "quantity": "3",
                    "unit": "pcs",
                    "unit_price": "1200.00",
                    "tax_code": "SV",
                    "tax_rate": "6"
                }
            ]
        }),
    )
    .await?;
    let quote_id = created["id"].as_i64().ok_or(Error::Invalid)?;
    let quote_number = created["number"].as_str().ok_or(Error::Invalid)?.to_owned();

    // 4. Print / PDF route renders the default `bilibi_templates` quotation layout.
    let pdf = download_quotation_pdf(&download, db, manager, quote_id).await?;
    check(
        pdf.content_type == "application/pdf"
            && pdf.filename == format!("quotation-{quote_number}.pdf")
            && pdf.bytes.starts_with(b"%PDF-")
            && pdf.bytes.len() > 1000,
        &format!(
            "quotation PDF download rendered {} ({} bytes)",
            pdf.filename,
            pdf.bytes.len()
        ),
    )?;

    // Amounts carry thousands groups and the currency's decimals.
    let printed = printed_words(&pdf.bytes)?;
    check(
        ["1,200.00", "MYR 3,600.00", "MYR 216.00", "MYR 3,816.00"]
            .iter()
            .all(|amount| printed.contains(amount)),
        "quotation PDF prints its amounts with thousands groups and two decimals",
    )?;

    // Unauthorized caller is refused on the PDF download route.
    let outsider_pdf = download_quotation_pdf(&download, db, outsider, quote_id).await;
    check(
        outsider_pdf.is_err(),
        "unauthorized caller is refused on quotation PDF download",
    )?;

    // 5. Verify tenant-customized print layout override via `base.templates.print.publish`.
    let print_get = registry
        .read(
            db,
            admin,
            "base.templates.print.get",
            &json!({"key": "commerce.sales.quotation", "language": "en"}),
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: base.templates.print.get: {error:?}");
            Error::Invalid
        })?;
    let default_layout = print_get["result"]["print"]["effective"]["layout"]
        .as_str()
        .ok_or(Error::Invalid)?;
    let review_token = print_get["result"]["print"]["review"]
        .as_str()
        .ok_or(Error::Invalid)?;
    let custom_layout = default_layout.replace(
        "\"text\": \"Quotation\"",
        "\"text\": \"Commercial Quotation\"",
    );
    check(
        custom_layout.contains("Commercial Quotation"),
        "default quotation print layout JSON contains Quotation heading for customization",
    )?;
    let _published = write(
        db,
        plans,
        admin,
        "base.templates.print.publish",
        json!({
            "key": "commerce.sales.quotation",
            "language": "en",
            "review": review_token,
            "layout": custom_layout
        }),
    )
    .await?;
    let custom_pdf = download_quotation_pdf(&download, db, manager, quote_id).await?;
    check(
        custom_pdf.bytes.starts_with(b"%PDF-") && custom_pdf.bytes != pdf.bytes,
        "tenant-customized quotation print override re-renders PDF cleanly",
    )?;
    // Restore packaged default layout cleanly.
    let after_pub = registry
        .read(
            db,
            admin,
            "base.templates.print.get",
            &json!({"key": "commerce.sales.quotation", "language": "en"}),
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let restore_token = after_pub["result"]["print"]["review"]
        .as_str()
        .ok_or(Error::Invalid)?;
    let _restored = write(
        db,
        plans,
        admin,
        "base.templates.print.restore",
        json!({
            "key": "commerce.sales.quotation",
            "language": "en",
            "review": restore_token
        }),
    )
    .await?;

    // 6. Preview `commerce.sales.quotation.send_email` (with `to` omitted -> defaults to contact email):
    //    must validate cleanly WITHOUT sending mail, creating a mail row, or flipping draft -> sent.
    let mailbox = mailer.dev_mailbox().ok_or(Error::Invalid)?;
    let before_entries = mailbox.entries().map_err(|_| Error::Internal)?.len();
    let (valid, preview) = preview_fields(
        plans,
        db,
        manager,
        "commerce.sales.quotation.send_email",
        json!({
            "company_id": COMPANY,
            "id": quote_id,
            "revision": 1
        }),
    )
    .await?;
    let p_res = &preview["results"][0]["preview"]["result"];
    check(
        valid
            && p_res["to"] == "buyer-contact@example.test"
            && p_res["status_before"] == "draft"
            && p_res["status_after"] == "sent"
            && p_res["attachment"] == format!("quotation-{quote_number}.pdf"),
        "preview send_email resolves contact email, default wording, attachment, and draft -> sent",
    )?;
    let after_preview_quote = sales
        .get(db, manager, COMPANY, "quotation", quote_id)
        .await?;
    let preview_mail_rows: i64 = checking
        .query_one(
            "SELECT count(*) FROM commerce_sales_quotation_mail WHERE tenant_id=$1 AND document_id=$2",
            &[&TENANT, &quote_id],
        )
        .await?
        .get(0);
    let after_preview_entries = mailbox.entries().map_err(|_| Error::Internal)?.len();
    check(
        after_preview_quote.status == "draft"
            && preview_mail_rows == 0
            && after_preview_entries == before_entries,
        "preview send_email sends no email, queues no row, and keeps quotation in draft",
    )?;

    // 7. Commit `commerce.sales.quotation.send_email` -> queues job + transitions draft -> sent ->
    //    executor delivers .eml with quotation PDF attachment!
    let sent_out = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.send_email",
        json!({
            "company_id": COMPANY,
            "id": quote_id,
            "revision": 1
        }),
    )
    .await?;
    let mail_id = sent_out["mail_id"].as_i64().ok_or(Error::Invalid)?;
    check(
        sent_out["status"] == "queued"
            && sent_out["to"] == "buyer-contact@example.test"
            && sent_out["record"]["status"] == "sent"
            && sent_out["record"]["revision"] == 2,
        "commit send_email queues mail and transitions draft quotation to sent",
    )?;
    run_until(pool, services, async {
        wait_for_mail_status(checking, mail_id, "sent").await
    })
    .await?;

    let entries = mailbox.entries().map_err(|_| Error::Internal)?;
    check(
        entries.len() > before_entries,
        "dev mailbox received the delivered quotation email",
    )?;
    let raw_eml = mailbox.read(&entries[0].id).map_err(|_| Error::Internal)?;
    let parse_limits = mailer.parse_limits(db).await.map_err(|_| Error::Internal)?;
    let parsed = parse_mail(raw_eml.as_bytes(), &parse_limits).map_err(|_| Error::Invalid)?;
    let pdf_part = parsed
        .attachments
        .iter()
        .find(|p| p.filename.as_deref() == Some(format!("quotation-{quote_number}.pdf").as_str()));
    check(
        parsed
            .to
            .iter()
            .any(|addr| addr.email == "buyer-contact@example.test")
            && parsed
                .subject
                .as_deref()
                .is_some_and(|s| s.contains(&quote_number))
            && parsed
                .text
                .as_deref()
                .is_some_and(|t| t.contains("Buyer Contact") && t.contains("MYR 3,816.00"))
            && pdf_part.is_some_and(|p| p.bytes.starts_with(b"%PDF-")),
        "delivered quotation .eml has expected recipient, subject, body, and PDF attachment",
    )?;

    // 8. Resending an already-`sent` quotation with an explicit `to` override succeeds without error!
    let resend_out = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.send_email",
        json!({
            "company_id": COMPANY,
            "id": quote_id,
            "to": "alt-buyer@example.test",
            "subject": format!("Updated copy: Quotation #{quote_number}"),
            "body": "Resending our quotation for your review."
        }),
    )
    .await?;
    let resend_mail_id = resend_out["mail_id"].as_i64().ok_or(Error::Invalid)?;
    check(
        resend_out["to"] == "alt-buyer@example.test" && resend_out["record"]["status"] == "sent",
        "resending already-sent quotation with explicit recipient succeeds",
    )?;
    run_until(pool, services, async {
        wait_for_mail_status(checking, resend_mail_id, "sent").await
    })
    .await?;

    // 9. Direct `Sales::send_quotation_email` facade method works inside a MutationTransaction.
    let facade_mail_id = {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                client,
                manager.mutation_context("walkthrough.facade_send_email"),
            )
            .await?;
        let out = sales
            .send_quotation_email(
                &mut tx,
                manager,
                &json!({
                    "company_id": COMPANY,
                    "id": quote_id,
                    "to": "facade-buyer@example.test"
                }),
            )
            .await
            .map_err(|_| Error::Invalid)?;
        tx.commit().await?;
        out["mail_id"].as_i64().ok_or(Error::Invalid)?
    };
    db.release();
    run_until(pool, services, async {
        wait_for_mail_status(checking, facade_mail_id, "sent").await
    })
    .await?;
    check(
        true,
        "Sales::send_quotation_email facade queues and delivers email",
    )?;

    // 10. Refusal & security checks:
    // 10a. Missing recipient email (quotation without contact and customer has blank email).
    let no_email_quote = write(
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
            "reference": "NO-EMAIL-QUOTE",
            "lines": [{
                "description": "Item without email",
                "quantity": "1",
                "unit": "pcs",
                "unit_price": "10.00",
                "tax_code": "ZERO",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    let no_email_id = no_email_quote["id"].as_i64().ok_or(Error::Invalid)?;
    let (valid, rev) = preview_fields(
        plans,
        db,
        manager,
        "commerce.sales.quotation.send_email",
        json!({"company_id": COMPANY, "id": no_email_id}),
    )
    .await?;
    check(
        !valid && rev["results"][0]["error"]["fields"]["to"].is_array(),
        "send_email refuses quotation with no contact or customer email when `to` is omitted",
    )?;

    // 10b. Invalid recipient email.
    let (valid, rev) = preview_fields(
        plans,
        db,
        manager,
        "commerce.sales.quotation.send_email",
        json!({"company_id": COMPANY, "id": no_email_id, "to": "not-an-email"}),
    )
    .await?;
    check(
        !valid && rev["results"][0]["error"]["fields"]["to"].is_array(),
        "send_email refuses malformed recipient email address",
    )?;

    // 10c. 0-line draft quotation.
    let empty_quote = write(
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
            "reference": "ZERO-LINE-QUOTE",
            "lines": []
        }),
    )
    .await?;
    let empty_id = empty_quote["id"].as_i64().ok_or(Error::Invalid)?;
    let (valid, rev) = preview_fields(
        plans,
        db,
        manager,
        "commerce.sales.quotation.send_email",
        json!({"company_id": COMPANY, "id": empty_id, "to": "buyer@example.test"}),
    )
    .await?;
    check(
        !valid && rev["results"][0]["error"]["fields"]["lines"].is_array(),
        "send_email refuses 0-line draft quotation",
    )?;

    // 10d. Rejected quotation is refused.
    write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.transition",
        json!({
            "company_id": COMPANY,
            "id": quote_id,
            "revision": 2,
            "status": "rejected",
            "reason": "Price too high"
        }),
    )
    .await?;
    let (valid, rev) = preview_fields(
        plans,
        db,
        manager,
        "commerce.sales.quotation.send_email",
        json!({"company_id": COMPANY, "id": quote_id, "to": "buyer@example.test"}),
    )
    .await?;
    check(
        !valid && rev["results"][0]["error"]["fields"]["status"].is_array(),
        "send_email refuses rejected quotation",
    )?;

    // 10e. Unauthorized caller (`outsider`) is refused.
    let outsider_res = plans
        .preview(
            db,
            &Held(outsider),
            &[PlannedOperation {
                key: "commerce.sales.quotation.send_email".into(),
                input: json!({"company_id": COMPANY, "id": no_email_id, "to": "buyer@example.test"}),
            }],
        )
        .await;
    let outsider_refused = match outsider_res {
        Err(_) => true,
        Ok(v) => v["valid"] == false,
    };
    check(
        outsider_refused,
        "unauthorized caller is refused on send_email",
    )?;

    // 10f. Cross-tenant caller is refused.
    let foreign_user: Option<(i64, i64)> = checking
        .query_opt(
            "SELECT tenant_id, id FROM users WHERE tenant_id <> $1 ORDER BY tenant_id, id LIMIT 1",
            &[&TENANT],
        )
        .await?
        .map(|r| (r.get(0), r.get(1)));
    if let Some((foreign_tenant, foreign_uid)) = foreign_user {
        let foreign_scope = {
            let client = db.get().await?;
            auth.authenticate(&**client, foreign_tenant, foreign_uid, "walkthrough".into())
                .await?
        };
        db.release();
        let cross_res = plans
            .preview(
                db,
                &Held(&foreign_scope),
                &[PlannedOperation {
                    key: "commerce.sales.quotation.send_email".into(),
                    input: json!({"company_id": COMPANY, "id": no_email_id, "to": "buyer@example.test"}),
                }],
            )
            .await;
        let cross_refused = match cross_res {
            Err(_) => true,
            Ok(v) => v["valid"] == false,
        };
        check(
            cross_refused,
            "cross-tenant caller is refused on send_email",
        )?;
        let cross_pdf = download_quotation_pdf(&download, db, &foreign_scope, no_email_id).await;
        check(
            cross_pdf.is_err(),
            "cross-tenant caller is refused on quotation PDF download",
        )?;
    }

    // 11. UI live proof: quotation detail page shows distinct "Send email", "Mark as sent",
    //     and "Print / PDF", opens the Send email modal, and queues email cleanly.
    let ui_quote = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "contact_id": contact_id,
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "reference": "UI-MAIL-PROOF",
            "lines": [{
                "description": "UI Proof Line",
                "quantity": "1",
                "unit": "pcs",
                "unit_price": "50.00",
                "tax_code": "ZERO",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    let ui_quote_id = ui_quote["id"].as_i64().ok_or(Error::Invalid)?;
    let path = HashMap::from([("id".into(), ui_quote_id.to_string())]);
    let query = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "quotation",
            scope: Some(manager),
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
            scope: manager,
            credential: &credential,
            input: LiveInput::Params(&query),
        })
        .await?;
    check(
        initial.html.contains("Send email")
            && initial.html.contains("Mark as sent")
            && initial.html.contains("commerce-sent")
            && initial
                .html
                .contains(&format!("/commerce/quotations/{ui_quote_id}/pdf")),
        "quotation UI renders distinct Send email, Mark as sent, and Print / PDF actions",
    )?;

    let open_evt = json!({ "type": "open_send_email" });
    let opened = state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: &credential,
            input: LiveInput::Event(&open_evt),
        })
        .await?;
    check(
        opened.html.contains("quotation-mail-modal")
            && opened.html.contains("buyer-contact@example.test"),
        "clicking Send email opens modal prefilled with linked contact email",
    )?;

    let submit_evt = json!({
        "type": "send_quotation_email",
        "mail[to]": "ui-buyer@example.test",
        "mail[subject]": "Quotation from UI test",
        "mail[body]": "Please find attached your quotation from the UI."
    });
    let permit = contracts.permit("commerce/sales.pages", "send_quotation_email");
    let submitted = page_write::during(
        page_write::Event {
            service: "commerce/sales.pages",
            name: "send_quotation_email".into(),
            permit,
        },
        state.update(LiveRequest {
            db,
            scope: manager,
            credential: &credential,
            input: LiveInput::Event(&submit_evt),
        }),
    )
    .await?;
    check(
        submitted.html.contains("Quotation email queued.")
            && submitted
                .html
                .contains("Quotation email is queued for ui-buyer@example.test."),
        "submitting Send email modal queues email and updates status banner on quotation page",
    )?;
    let ui_mail_id: i64 = checking
        .query_one(
            "SELECT id FROM commerce_sales_quotation_mail WHERE tenant_id=$1 AND document_id=$2 ORDER BY id DESC LIMIT 1",
            &[&TENANT, &ui_quote_id],
        )
        .await?
        .get(0);
    run_until(pool, services, async {
        wait_for_mail_status(checking, ui_mail_id, "sent").await
    })
    .await?;
    let refreshed = state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: &credential,
            input: LiveInput::Refresh,
        })
        .await?;
    check(
        refreshed
            .html
            .contains("Quotation email was sent to ui-buyer@example.test."),
        "after queue delivery, quotation detail page displays sent status",
    )?;

    crate::quotation_mail_security::run(
        db,
        pool,
        services,
        plans,
        boundary,
        grants,
        checking,
        admin,
        manager,
        ui_quote_id,
    )
    .await?;

    for (event, key) in [
        ("quotation_transition", "accepted"),
        ("order_from_quotation", ""),
    ] {
        let service = "commerce/sales.pages";
        let payload = json!({"type": event, "key": key});
        let result = page_write::during(
            page_write::Event {
                service,
                name: event.into(),
                permit: contracts.permit(service, event),
            },
            state.update(LiveRequest {
                db,
                scope: manager,
                credential: &credential,
                input: LiveInput::Event(&payload),
            }),
        )
        .await?;
        if key == "accepted" {
            check(
                result.html.contains("Create sales order")
                    && !result.html.contains("commerce-confirm"),
                "accepting a quotation exposes the order action immediately",
            )?;
        } else {
            let url = result.redirect.ok_or(Error::Invalid)?;
            check(
                url.starts_with("/commerce/sales-orders/")
                    && result.html.contains(&url)
                    && !result.html.contains("commerce-create-order"),
                "conversion opens the draft and replaces Create with the same order link",
            )?;
        }
    }

    Ok(())
}
