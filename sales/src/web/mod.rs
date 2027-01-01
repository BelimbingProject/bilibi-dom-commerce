use crate::{prepare::text, Sales};
use askama::Template;
use bilibi_agent_api::page::PageContracts;
use bilibi_custom_fields::CustomFields;
use bilibi_database::{Error, Result};
use bilibi_datetime::DisplayPolicy;
use bilibi_grid::PageViews;
use bilibi_module_registry::{
    contributions::{Access, Embed, EmbedContext, EMBEDS},
    Contribution,
};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        Change as LiveChange, LiveState, MountFuture, Page, PageBody, PageFuture, PageRequest,
        PanelSpec, Subscription as LiveSubscription,
    },
    Html,
};
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::HashMap, str::FromStr, sync::Arc};

mod by_item;
mod counter;
mod counter_actions;
mod counter_view;
mod custom_ui;
mod documents;
mod documents_actions;
mod documents_email;
mod documents_facts;
mod documents_grid;
mod documents_history;
mod documents_inline;
mod documents_lot_modal;
mod documents_lots;
mod documents_margin;
mod documents_pickers;
mod documents_pricing;
mod documents_view;
mod drops;
mod pricing;
mod pricing_view;
mod product_panel;
mod terms;

use documents::DocState as State;

#[derive(Clone)]
pub(crate) struct RecordPanel {
    pub(crate) id: String,
    pub(crate) record_kind: &'static str,
    pub(crate) slot: &'static str,
    pub(crate) embed: &'static str,
    pub(crate) access: Access,
}

pub(crate) fn record_kind_for(kind: &str) -> &'static str {
    match kind {
        "quotation" => "commerce/sales.quotation",
        "delivery" => "commerce/sales.delivery",
        "return" => "commerce/sales.return",
        _ => "commerce/sales.order",
    }
}

pub(crate) fn header_action_slot(kind: &str) -> &'static str {
    match kind {
        "quotation" => "record.sales_quotation.actions",
        "delivery" => "record.sales_delivery.actions",
        "return" => "record.sales_return.actions",
        _ => "record.sales_order.actions",
    }
}

pub(crate) fn record_panels() -> bilibi_module_registry::Result<Vec<RecordPanel>> {
    let mut panels = Vec::new();
    for entry in inventory::iter::<Contribution>
        .into_iter()
        .filter(|entry| entry.consumer == EMBEDS)
    {
        let embed = entry.get::<Embed>()?;
        if let EmbedContext::Record { kind } = embed.context {
            if matches!(
                kind,
                "commerce/sales.quotation"
                    | "commerce/sales.order"
                    | "commerce/sales.delivery"
                    | "commerce/sales.return"
            ) {
                panels.push(RecordPanel {
                    id: format!("sales-record-panel-{}", entry.id.replace(['.', '/'], "-")),
                    record_kind: kind,
                    slot: embed.slot,
                    embed: entry.id,
                    access: embed.access,
                });
            }
        }
    }
    panels.sort_by(|a, b| a.embed.cmp(b.embed));
    Ok(panels)
}

fn select_panels(
    available: &[RecordPanel],
    record: &crate::Record,
    admits: impl Fn(&RecordPanel) -> bool,
) -> Vec<documents::DocPanel> {
    let rec_kind = record_kind_for(&record.kind);
    let hide_header_actions =
        matches!(record.kind.as_str(), "order" | "delivery") && crate::external::is_marked(record);
    let action_slot = header_action_slot(&record.kind);
    available
        .iter()
        .filter(|&panel| {
            panel.record_kind == rec_kind
                && admits(panel)
                && !(hide_header_actions && panel.slot == action_slot)
        })
        .map(|panel| documents::DocPanel {
            slot: panel.slot,
            spec: PanelSpec {
                id: panel.id.clone(),
                embed: panel.embed.into(),
                path: [
                    ("id".into(), record.id.to_string()),
                    ("company_id".into(), record.company_id.to_string()),
                    ("kind".into(), record.kind.clone()),
                    ("status".into(), record.status.clone()),
                    ("panel".into(), panel.id.clone()),
                ]
                .into(),
                query: HashMap::new(),
            },
        })
        .collect()
}

#[derive(Default)]
pub(super) struct InvoiceWatch {
    tenant: i64,
    doc_id: i64,
    pending: Option<bilibi_database::Subscription>,
    waiting: Option<tokio::sync::watch::Sender<bool>>,
    bridge: Option<tokio::task::JoinHandle<()>>,
}

impl InvoiceWatch {
    pub(super) async fn subscribe(
        notifications: Option<&bilibi_database::Notifications>,
        tenant: i64,
        doc_id: i64,
    ) -> Self {
        let pending = match notifications {
            Some(notifications) => notifications
                .subscribe(crate::invoice::NOTIFY_CHANNEL)
                .await
                .ok(),
            None => None,
        };
        Self {
            tenant,
            doc_id,
            pending,
            waiting: Some(tokio::sync::watch::channel(false).0),
            bridge: None,
        }
    }

    pub(super) fn set_waiting(&self, pending: bool) {
        if let Some(waiting) = &self.waiting {
            waiting.send_if_modified(|current| {
                if *current == pending {
                    return false;
                }
                *current = pending;
                true
            });
        }
    }

    pub(super) fn subscriptions(&mut self) -> Vec<LiveSubscription> {
        let Some(mut waiting) = self.waiting.as_ref().map(|state| state.subscribe()) else {
            return Vec::new();
        };
        let mut notices = self.pending.take();
        let (sender, receiver) = tokio::sync::broadcast::channel(4);
        let tenant = self.tenant;
        let doc_id = self.doc_id;
        self.bridge = Some(tokio::spawn(async move {
            let mut recheck = tokio::time::interval(std::time::Duration::from_secs(10));
            recheck.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                let pending = *waiting.borrow_and_update();
                let matched = tokio::select! {
                    changed = waiting.changed() => {
                        if changed.is_err() { break; }
                        recheck.reset();
                        continue;
                    }
                    notice = async { notices.as_mut().expect("subscribed").next().await }, if notices.is_some() => match notice {
                        Some(bilibi_database::Notice::Payload(payload)) => crate::invoice::matches_notification(&payload, tenant, doc_id),
                        Some(bilibi_database::Notice::Refresh) => true,
                        None => { notices = None; continue; }
                    },
                    // Recheck only outstanding drafts if a notification was missed.
                    _ = recheck.tick(), if pending => true,
                };
                if matched && sender.send(LiveChange { tenant, user: None }).is_err() {
                    break;
                }
            }
        }));
        vec![LiveSubscription { receiver }]
    }
}

impl Drop for InvoiceWatch {
    fn drop(&mut self) {
        if let Some(task) = self.bridge.take() {
            task.abort();
        }
    }
}

pub(crate) struct Pages {
    pub(super) sales: Arc<Sales>,
    pub(super) currencies: Arc<bilibi_currency::Currencies>,
    pub(super) products: Arc<bilibi_product::Products>,
    pub(super) records: Arc<bilibi_records::Records>,
    pub(super) parties: Arc<bilibi_tenancy::PartyProofs>,
    pub(super) custom_fields: Arc<CustomFields>,
    pub(super) contracts: Arc<PageContracts>,
    pub(super) views: Arc<PageViews>,
    pub(super) display: Arc<DisplayPolicy>,
    pub(super) locales: Arc<bilibi_locale::Locales>,
    pub(super) panels: Vec<RecordPanel>,
    pub(super) directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    pub(super) notifications: Option<Arc<bilibi_database::Notifications>>,
}

impl Pages {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        sales: Arc<Sales>,
        contracts: Arc<PageContracts>,
        views: Arc<PageViews>,
        display: Arc<DisplayPolicy>,
        locales: Arc<bilibi_locale::Locales>,
        currencies: Arc<bilibi_currency::Currencies>,
        products: Arc<bilibi_product::Products>,
        records: Arc<bilibi_records::Records>,
        parties: Arc<bilibi_tenancy::PartyProofs>,
        custom_fields: Arc<CustomFields>,
        directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    ) -> Self {
        Self {
            sales,
            currencies,
            products,
            records,
            parties,
            custom_fields,
            contracts,
            views,
            display,
            locales,
            panels: Vec::new(),
            directory,
            notifications: None,
        }
    }

    pub(crate) fn with_panels(mut self, panels: Vec<RecordPanel>) -> Self {
        self.panels = panels;
        self
    }

    pub(crate) fn with_notifications(
        mut self,
        notifications: Option<Arc<bilibi_database::Notifications>>,
    ) -> Self {
        self.notifications = notifications;
        self
    }
}

pub(super) fn render(t: &impl Template) -> Result<Html> {
    Html::render(t).map_err(|_| Error::Internal)
}

pub(super) fn title_case(value: &str) -> String {
    let mut chars = value.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// A saved amount in full: it already carries its currency's decimals.
pub(crate) fn format_money(raw: &str) -> String {
    Decimal::from_str(raw.trim())
        .map(|amount| bilibi_locale::money_in_full(amount, amount.scale()))
        .unwrap_or_else(|_| raw.to_owned())
}

fn with_currency(amount: String, currency: &str) -> String {
    let code = currency.trim();
    if amount.is_empty() || code.is_empty() {
        amount
    } else {
        format!("{amount} {code}")
    }
}

/// A saved amount with the document currency, e.g. `1,234.00 MYR`.
pub(crate) fn format_money_with_currency(raw: &str, currency: &str) -> String {
    with_currency(format_money(raw), currency)
}

/// A unit price keeps every decimal it has, and shows at least the currency's.
pub(super) fn format_price(raw: &str, places: u32) -> String {
    Decimal::from_str(raw.trim())
        .map(|price| bilibi_locale::unit_price(price, places))
        .unwrap_or_else(|_| raw.to_owned())
}

/// A unit price with the document currency.
pub(super) fn format_price_with_currency(raw: &str, places: u32, currency: &str) -> String {
    with_currency(format_price(raw, places), currency)
}

pub(super) fn format_quantity(raw: &str) -> String {
    Decimal::from_str(raw.trim())
        .map(bilibi_locale::quantity)
        .unwrap_or_else(|_| raw.to_owned())
}

pub(super) fn current_company(scope: &Scope) -> Option<i64> {
    scope
        .current_company()
        .map(|company| company.get())
        .filter(|id| *id > 0)
}

pub(super) fn review_refusal(review: &Value) -> String {
    let messages = review["results"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["error"]["fields"].as_object())
        .flat_map(|fields| fields.values())
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    if messages.is_empty() {
        bilibi_ui::stale_record().into()
    } else {
        messages.join(" ")
    }
}

/// Every `form[…]` field as posted. Nothing is counted or clipped here: a long
/// order has several fields per line, and the owner names a text that is too long.
pub(super) fn posted(v: &Value) -> HashMap<String, String> {
    v.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, val)| {
            let key = k
                .strip_suffix("[]")
                .unwrap_or(k)
                .strip_prefix("form[")?
                .strip_suffix(']')?;
            let value = if let Some(s) = val.as_str() {
                s.to_owned()
            } else {
                val.as_array()?
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(",")
            };
            Some((key.to_owned(), value))
        })
        .collect()
}

pub(super) fn kind_from_op(op: &str) -> &'static str {
    match op {
        "quotation" | "quotations" => "quotation",
        "delivery" | "deliveries" => "delivery",
        "return" | "returns" => "return",
        _ => "order",
    }
}

pub(super) fn title_for_kind(k: &str) -> &'static str {
    match k {
        "quotation" => "Quotations",
        "delivery" => "Delivery orders",
        "return" => "Sales returns",
        _ => "Sales orders",
    }
}

pub(super) fn path_for_kind(k: &str) -> &'static str {
    match k {
        "quotation" => "/commerce/quotations",
        "delivery" => "/commerce/delivery-orders",
        "return" => "/commerce/sales-returns",
        _ => "/commerce/sales-orders",
    }
}

pub(super) fn contract_error_message(e: &bilibi_agent_api::Error) -> String {
    match e {
        bilibi_agent_api::Error::InvalidInput(fields) => fields
            .values()
            .flatten()
            .cloned()
            .collect::<Vec<_>>()
            .join(" "),
        bilibi_agent_api::Error::Forbidden | bilibi_agent_api::Error::Backend(Error::Forbidden) => {
            bilibi_ui::forbidden("do that")
        }
        error if error.is_conflict() => bilibi_ui::stale_record().into(),
        other => other.to_string(),
    }
}

pub(super) fn clear_flash_only(v: &Value) -> bool {
    text(v, "type") == "clear-flash"
}

#[derive(Template)]
#[template(
    source = r#"{% if !name.is_empty() %}<span class="inline-flex flex-wrap items-baseline gap-1.5"><span>{{ name }}</span><span class="italic text-ink-muted">{{ code }}</span></span>{% else %}{{ code }}{% endif %}"#,
    ext = "html"
)]
struct CustomerCell<'a> {
    name: &'a str,
    code: &'a str,
}

pub(super) fn customer_cell(name: &str, code: &str) -> Result<Html> {
    render(&CustomerCell { name, code })
}

impl Page<Scope, Error> for Pages {
    fn title(&self, op: &str) -> Option<&'static str> {
        match op {
            "incoterms" => Some("Incoterms"),
            "payment_terms" => Some("Payment terms"),
            "customer_prices" => Some("Customer prices"),
            "product_counter" => None,
            _ => Some(title_for_kind(kind_from_op(op))),
        }
    }
    fn render<'a>(&'a self, r: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let scope = r.scope.ok_or(Error::Unauthorized)?;
            match r.operation {
                "product_counter" => {
                    let mut state = product_panel::ProductCounterPanel::new(self, r.path)?;
                    state.load(r.db, scope).await?;
                    Ok(PageBody {
                        html: state.view()?.to_string(),
                        live: true,
                        title: None,
                    })
                }
                "incoterms" => {
                    let mut state =
                        terms::TermsState::new(self, terms::TermsKind::Incoterms, r.query)?;
                    state.load(r.db, scope).await?;
                    Ok(PageBody {
                        html: state.view()?.to_string(),
                        live: true,
                        title: Some("Incoterms".into()),
                    })
                }
                "payment_terms" => {
                    let mut state =
                        terms::TermsState::new(self, terms::TermsKind::PaymentTerms, r.query)?;
                    state.load(r.db, scope).await?;
                    Ok(PageBody {
                        html: state.view()?.to_string(),
                        live: true,
                        title: Some("Payment terms".into()),
                    })
                }
                "customer_prices" => {
                    let mut state = pricing::PricingState::new(self, r.query, r.framed)?;
                    state.load(r.db, scope).await?;
                    Ok(PageBody {
                        html: state.view()?.to_string(),
                        live: true,
                        title: Some("Customer prices".into()),
                    })
                }
                _ => {
                    let mut state =
                        documents::DocState::new(self, r.operation, r.path, r.query, r.framed)?;
                    state.load(r.db, scope).await?;
                    Ok(PageBody {
                        html: state.view()?.to_string(),
                        live: true,
                        title: Some(state.heading()),
                    })
                }
            }
        })
    }
    fn mount<'a>(&'a self, r: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            let boxed: Box<dyn LiveState<Scope, Error>> = match r.operation {
                "product_counter" => {
                    Box::new(product_panel::ProductCounterPanel::new(self, r.path)?)
                }
                "incoterms" => Box::new(terms::TermsState::new(
                    self,
                    terms::TermsKind::Incoterms,
                    r.query,
                )?),
                "payment_terms" => Box::new(terms::TermsState::new(
                    self,
                    terms::TermsKind::PaymentTerms,
                    r.query,
                )?),
                "customer_prices" => Box::new(pricing::PricingState::new(self, r.query, r.framed)?),
                _ => {
                    let mut state =
                        documents::DocState::new(self, r.operation, r.path, r.query, r.framed)?;
                    if let (Some(scope), Some(id)) = (r.scope, state.id) {
                        if matches!(state.kind, "quotation" | "order") {
                            state.invoice_watch = InvoiceWatch::subscribe(
                                self.notifications.as_deref(),
                                scope.tenant(),
                                id,
                            )
                            .await;
                        }
                    }
                    Box::new(state)
                }
            };
            Ok(Some(boxed))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_with_currency_keeps_amount_and_code_together() {
        assert_eq!(format_money_with_currency("1234.50", "MYR"), "1,234.50 MYR");
        assert_eq!(format_money_with_currency("3752", "JPY"), "3,752 JPY");
        assert_eq!(format_money_with_currency("10.00", ""), "10.00");
        assert_eq!(format_money_with_currency("", "MYR"), "");
    }
}
