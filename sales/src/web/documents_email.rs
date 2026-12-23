//! Quotation email modal state, event handling, and rendering for the
//! quotation detail page.
use super::{contract_error_message, documents::DocState, render};
use crate::{
    contributions::PAGES,
    prepare::text,
    quotation_email::{default_email_draft, latest_mail, MailSummary},
    Record,
};
use bilibi_agent_api::page::Call;
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Button, ButtonVariant, Card, Field, FlashMap, Form, Html, InputKind, Modal, ModalWidth,
    StatusKind,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

#[derive(Default)]
pub(super) struct EmailState {
    pub(super) open: bool,
    pub(super) form: HashMap<String, String>,
    pub(super) errors: BTreeMap<String, Vec<String>>,
    pub(super) latest: Option<MailSummary>,
}

impl DocState {
    pub(super) async fn load_quotation_mail(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<()> {
        if self.kind != "quotation" {
            self.email.latest = None;
            return Ok(());
        }
        let client = db.get().await?;
        self.email.latest = latest_mail(&**client, scope.tenant(), company, id).await?;
        Ok(())
    }

    pub(super) async fn handle_email_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        v: &Value,
    ) -> Result<bool> {
        match event {
            "open_send_email" => {
                if self.kind == "quotation" && self.manage {
                    if let Some(record) = self.record.clone().filter(|r| {
                        r.company_id > 0 && matches!(r.status.as_str(), "draft" | "sent")
                    }) {
                        let client = db.get().await?;
                        let (to, subject, body) =
                            default_email_draft(&**client, scope, record.company_id, &record)
                                .await
                                .unwrap_or_else(|_| {
                                    (
                                        String::new(),
                                        format!("Quotation #{}", record.code),
                                        "Please find the quotation attached.".into(),
                                    )
                                });
                        self.email.form = HashMap::from([
                            ("to".into(), to),
                            ("subject".into(), subject),
                            ("body".into(), body),
                        ]);
                        self.email.errors.clear();
                        self.email.open = true;
                    }
                }
                Ok(true)
            }
            "close_send_email" => {
                self.email.open = false;
                self.email.errors.clear();
                Ok(true)
            }
            "send_quotation_email" => {
                if self.kind == "quotation" {
                    let posted: HashMap<String, String> = v
                        .as_object()
                        .into_iter()
                        .flatten()
                        .filter_map(|(k, val)| {
                            let key = k.strip_prefix("mail[")?.strip_suffix(']')?;
                            Some((key.to_owned(), val.as_str()?.to_owned()))
                        })
                        .collect();
                    self.email.form = posted;
                    if let Some(record) = self.record.clone().filter(|r| r.company_id > 0) {
                        let input = json!({
                            "company_id": record.company_id,
                            "id": record.id,
                            "revision": record.revision,
                            "to": self.email.form.get("to").cloned().unwrap_or_default(),
                            "subject": self.email.form.get("subject").cloned().unwrap_or_default(),
                            "body": self.email.form.get("body").cloned().unwrap_or_default(),
                        });
                        let call = Call {
                            scope,
                            credential,
                            service: PAGES,
                            event: "send_quotation_email",
                            contract: "commerce.sales.quotation.send_email",
                        };
                        match self.contracts.submit(db, &call, input).await {
                            Ok(_) => {
                                self.email.open = false;
                                self.email.errors.clear();
                                self.email.form.clear();
                                self.flash =
                                    Some((StatusKind::Success, "Quotation email queued.".into()));
                            }
                            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                                self.email.errors = fields;
                            }
                            Err(e) => {
                                self.email
                                    .errors
                                    .insert("base".into(), vec![contract_error_message(&e)]);
                            }
                        }
                    }
                }
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

pub(super) fn render_email_status(state: &DocState) -> Result<Html> {
    if state.kind != "quotation" {
        return Ok(Html::EMPTY);
    }
    let Some(summary) = &state.email.latest else {
        return Ok(Html::EMPTY);
    };
    let text = match summary.status.as_str() {
        "queued" => format!("Quotation email is queued for {}.", summary.recipient),
        "sent" => format!("Quotation email was sent to {}.", summary.recipient),
        "failed" => format!(
            "The quotation email to {} could not be sent. Try sending again.",
            summary.recipient
        ),
        _ => format!(
            "Delivery to {} could not be confirmed. Check with the recipient before sending again.",
            summary.recipient
        ),
    };
    render(&Card {
        id: "quotation-mail-status",
        body: Html::text(&text),
        ..Card::default()
    })
}

pub(super) fn render_email_modal(state: &DocState, record: &Record) -> Result<Html> {
    if state.kind != "quotation" || !state.email.open {
        return Ok(Html::EMPTY);
    }
    let mut body = Html::EMPTY;
    if let Some(base_errors) = state.email.errors.get("base") {
        for err in base_errors {
            body.push(&render(&bilibi_ui::Alert {
                kind: StatusKind::Error,
                body: Html::text(err),
                ..bilibi_ui::Alert::default()
            })?);
        }
    }
    for (key, label, kind) in [
        ("to", "Email address", InputKind::Email),
        ("subject", "Subject", InputKind::Text),
        ("body", "Message", InputKind::Textarea),
    ] {
        let field = Field::in_form("mail", key)
            .id(format!("quotation-mail-{key}"))
            .label(label)
            .kind(kind)
            .value(state.email.form.get(key).cloned().unwrap_or_default())
            .errors(state.email.errors.get(key).cloned().unwrap_or_default())
            .required();
        body.push(&render(&field)?);
    }
    let mut actions = render(&Button {
        id: "quotation-mail-cancel",
        button_type: "button",
        event: "close_send_email",
        body: Html::text("Cancel"),
        ..Button::default()
    })?;
    actions.push(&render(&Button {
        id: "quotation-mail-send",
        button_type: "submit",
        variant: ButtonVariant::Primary,
        working: "Sending…",
        body: Html::text("Send email"),
        ..Button::default()
    })?);
    let form = render(&Form {
        id: "quotation-mail-form",
        event: "send_quotation_email",
        change: false,
        class: "mt-4",
        body,
        actions,
    })?;
    let description = if record.status == "draft" {
        "Attaches the quotation PDF and marks this quotation as sent."
    } else {
        "The quotation PDF will be attached."
    };
    let mut flash = FlashMap::default();
    if let Some(err) = state
        .email
        .errors
        .get("lines")
        .or_else(|| state.email.errors.get("valid_until"))
        .or_else(|| state.email.errors.get("status"))
        .and_then(|v| v.first())
    {
        flash.error = err;
    }
    render(&Modal {
        id: "quotation-mail-modal",
        title: "Send quotation by email",
        cancel_event: "close_send_email",
        width: ModalWidth::Narrow,
        description,
        flash: (!flash.error.is_empty()).then_some(flash),
        body: form,
        ..Modal::default()
    })
}

pub(super) fn status_filter_options(kind: &str) -> &'static [(&'static str, &'static str)] {
    match kind {
        "quotation" => &[
            ("", "All statuses"),
            ("draft", "Draft"),
            ("sent", "Sent"),
            ("accepted", "Accepted"),
            ("rejected", "Rejected"),
            ("expired", "Expired"),
        ],
        "delivery" => &[
            ("", "All statuses"),
            ("draft", "Draft"),
            ("shipped", "Shipped"),
            ("delivered", "Delivered"),
            ("finished", "Finished"),
            ("cancelled", "Cancelled"),
        ],
        "return" => &[
            ("", "All statuses"),
            ("draft", "Draft"),
            ("received", "Received"),
            ("cancelled", "Cancelled"),
        ],
        _ => &[
            ("", "All statuses"),
            ("draft", "Draft"),
            ("confirmed", "Confirmed"),
            ("finished", "Finished"),
            ("cancelled", "Cancelled"),
        ],
    }
}

pub(super) fn quotation_status_label(kind: &str, status: &str) -> &'static str {
    if kind == "quotation" {
        match status {
            "sent" => "Mark as sent (status only, does not email)",
            "accepted" => "Accepted",
            "rejected" => "Rejected",
            "expired" => "Expired",
            _ => "Update status",
        }
    } else {
        match status {
            "shipped" => "Shipped",
            "delivered" => "Delivered",
            "received" => "Received",
            "confirmed" => "Confirmed",
            "cancelled" => "Cancelled",
            _ => "Update status",
        }
    }
}

pub(super) fn quotation_confirm_copy(
    kind: &str,
    input: &Value,
) -> (&'static str, String, &'static str) {
    let status = text(input, "status");
    if kind == "quotation" && status == "sent" {
        return (
            "Mark quotation as sent?",
            "Marks the status as sent without emailing the PDF (use Send email instead).".into(),
            "Mark as sent",
        );
    }
    let detail = match status {
        "confirmed" => "Set status to confirmed so Finance can prepare an invoice.".to_owned(),
        "delivered" => "This prepares an invoice.".to_owned(),
        "received" => "Set status to received for stock and credit notes.".to_owned(),
        _ => format!("Set status to {status} (kept in status history)."),
    };
    ("Change this record?", detail, "Confirm")
}
