//! Status transition rules and actionable error messages for sales documents.
use bilibi_agent_api::{Error, Result};

fn invalid_transition(document: &str, from: &str, to: &str, allowed: &[&str]) -> Error {
    let message = if allowed.is_empty() {
        format!(
            "Cannot move a {document} from {from} to {to}. No further status transitions are allowed from {from}."
        )
    } else {
        format!(
            "Cannot move a {document} from {from} to {to}. Allowed next statuses from {from}: {}.",
            allowed.join(", ")
        )
    };
    bilibi_agent_api::invalid("status", message)
}

pub(crate) fn check_quotation(from: &str, to: &str, valid_until: &str, today: &str) -> Result<()> {
    let past_expiry = valid_until < today;
    match (from, to) {
        ("draft", "sent" | "accepted" | "rejected") => {
            if past_expiry {
                return Err(bilibi_agent_api::invalid(
                    "valid_until",
                    format!(
                        "This quotation expired on {valid_until}. Update valid_until or create a new quotation."
                    ),
                ));
            }
            Ok(())
        }
        ("sent", "accepted" | "rejected") if !past_expiry => Ok(()),
        ("sent", "expired") if past_expiry => Ok(()),
        ("sent", "accepted" | "rejected") => Err(bilibi_agent_api::invalid(
            "status",
            format!(
                "Cannot move a sent quotation to {to} because valid_until ({valid_until}) has passed. Allowed next statuses after expiry: expired."
            ),
        )),
        ("sent", "expired") => Err(bilibi_agent_api::invalid(
            "status",
            format!(
                "Cannot mark a sent quotation as expired before valid_until ({valid_until}) has passed. Allowed next statuses from sent: accepted, rejected."
            ),
        )),
        ("sent", _) if past_expiry => Err(bilibi_agent_api::invalid(
            "status",
            format!(
                "Cannot move a quotation from sent to {to} because valid_until ({valid_until}) has passed. Allowed next statuses after expiry: expired."
            ),
        )),
        ("sent", _) => Err(invalid_transition(
            "quotation",
            from,
            to,
            &["accepted", "rejected"],
        )),
        ("draft", _) => Err(invalid_transition(
            "quotation",
            from,
            to,
            &["sent", "accepted", "rejected"],
        )),
        _ => Err(invalid_transition("quotation", from, to, &[])),
    }
}

pub(crate) fn check_order(from: &str, to: &str) -> Result<()> {
    match (from, to) {
        ("draft", "confirmed" | "cancelled") | ("confirmed", "cancelled") => Ok(()),
        ("draft", _) => Err(invalid_transition(
            "sales order",
            from,
            to,
            &["confirmed", "cancelled"],
        )),
        ("confirmed", _) => Err(invalid_transition("sales order", from, to, &["cancelled"])),
        _ => Err(invalid_transition("sales order", from, to, &[])),
    }
}

pub(crate) fn check_delivery(from: &str, to: &str) -> Result<()> {
    match (from, to) {
        ("draft", "shipped" | "delivered" | "cancelled")
        | ("shipped", "delivered" | "cancelled") => Ok(()),
        ("draft", _) => Err(invalid_transition(
            "delivery order",
            from,
            to,
            &["shipped", "delivered", "cancelled"],
        )),
        ("shipped", _) => Err(invalid_transition(
            "delivery order",
            from,
            to,
            &["delivered", "cancelled"],
        )),
        _ => Err(invalid_transition("delivery order", from, to, &[])),
    }
}

pub(crate) fn check_return(from: &str, to: &str) -> Result<()> {
    match (from, to) {
        ("draft", "received" | "cancelled") => Ok(()),
        ("draft", _) => Err(invalid_transition(
            "sales return",
            from,
            to,
            &["received", "cancelled"],
        )),
        _ => Err(invalid_transition("sales return", from, to, &[])),
    }
}
