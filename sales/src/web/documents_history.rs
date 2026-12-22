//! Actor name resolution and shared status history timeline rendering for
//! Commerce documents.
use super::{documents::DocState, render, title_case};
use crate::prepare::text;
use bilibi_database::{Db, Result};
use bilibi_principal_directory::{PrincipalKind, PrincipalRef, Query, Ranked};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    history::{Circle, Event, History, Person},
    Card, Html, SectionHeading,
};
use serde_json::json;

impl DocState {
    pub(super) async fn name_actors(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        if self.history.is_empty() {
            return Ok(());
        }
        let mut refs = Vec::new();
        for row in &self.history {
            for key in ["user_id", "impersonator_id"] {
                if let Some(id) = row[key].as_i64().filter(|id| *id > 0) {
                    if let Ok(principal) = PrincipalRef::new(PrincipalKind::User, id) {
                        refs.push(principal);
                    }
                }
            }
        }
        let client = db.get().await?;
        let ranked = self
            .directory
            .rank(&**client, scope, &refs, &Query::default())
            .await
            .ok();
        for row in &mut self.history {
            let user = actor_label(row["user_id"].as_i64().unwrap_or(0), ranked.as_ref());
            row["user_label"] = json!(user);
            if let Some(id) = row["impersonator_id"].as_i64().filter(|id| *id > 0) {
                row["impersonator_label"] = json!(actor_label(id, ranked.as_ref()));
            }
        }
        Ok(())
    }
}

pub(super) fn render_history(state: &DocState) -> Result<Html> {
    if state.history.is_empty() {
        return Ok(Html::EMPTY);
    }
    let mut events = Vec::with_capacity(state.history.len());
    for (index, h) in state.history.iter().rev().enumerate() {
        let from = text(h, "from");
        let to = text(h, "to");
        let reason = text(h, "reason");
        let when = text(h, "at")
            .parse::<jiff::Timestamp>()
            .unwrap_or(jiff::Timestamp::UNIX_EPOCH);
        let id = h["id"]
            .as_i64()
            .map(|id| format!("commerce-history-{id}"))
            .unwrap_or_else(|| format!("commerce-history-{index}"));
        let same_status = !from.is_empty() && from == to;
        let status = if from.is_empty() {
            title_case(to)
        } else if same_status && !reason.is_empty() {
            reason.to_owned()
        } else {
            format!("{} → {}", title_case(from), title_case(to))
        };
        let mut event = Event::new(id, when, status);
        event.circle = if from.is_empty() {
            Circle::Created
        } else if same_status {
            Circle::Neutral
        } else {
            match to {
                "accepted" | "confirmed" | "delivered" | "received" => Circle::Done,
                "rejected" | "cancelled" | "expired" => Circle::Rejected,
                _ => Circle::Neutral,
            }
        };
        let user = text(h, "user_label");
        if !user.is_empty() {
            event.person = Person::named(user);
        }
        let impersonator = text(h, "impersonator_label");
        if !impersonator.is_empty() {
            event.tags.push(format!("Impersonated by {impersonator}"));
        }
        if !reason.is_empty() && !same_status {
            event.comment = Some(reason.to_owned());
        }
        events.push(event);
    }
    let mut body = render(&SectionHeading {
        id: "commerce-history-heading",
        title: "Status history",
        ..SectionHeading::default()
    })?;
    body.push(&render(&History::new(
        "commerce-history-list",
        "Status history",
        events,
        &state.display.timezone,
        state.display.mode.as_str(),
    ))?);
    render(&Card {
        id: "commerce-history",
        role: "region",
        labelledby: "commerce-history-heading",
        body,
        ..Card::default()
    })
}

fn actor_label(id: i64, ranked: Option<&Ranked>) -> String {
    if id <= 0 {
        return format!("Account {id}");
    }
    let Ok(principal) = PrincipalRef::new(PrincipalKind::User, id) else {
        return format!("Account {id}");
    };
    ranked
        .map(|ranked| ranked.label(principal))
        .unwrap_or_else(|| principal.durable_label())
}
