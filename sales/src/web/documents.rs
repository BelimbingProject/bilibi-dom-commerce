//! List, create and detail live state for quotations, sales orders, delivery orders and sales returns.
use super::{
    current_company, custom_ui, documents_view, kind_from_op, select_panels, title_for_kind, Pages,
    RecordPanel,
};
use crate::{
    catalog::{self, Incoterm, PaymentTerm},
    custom,
    prepare::text,
    Record, Sales, CONFIRM, MANAGE, VIEW,
};
use bilibi_agent_api::page::PageContracts;
use bilibi_custom_fields::{CustomFields, Definition};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{DisplayContext, DisplayPolicy};
use bilibi_grid::PageColumns;
use bilibi_module_registry::contributions::Viewer;
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, PanelSpec},
    *,
};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    str::FromStr,
    sync::{Arc, LazyLock},
};

static SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        filters: BTreeMap::from([
            (
                "status".into(),
                Filter::one_of(
                    &[
                        "",
                        "draft",
                        "sent",
                        "accepted",
                        "rejected",
                        "expired",
                        "shipped",
                        "delivered",
                        "received",
                        "confirmed",
                        "to_deliver",
                        "finished",
                        "cancelled",
                    ],
                    "",
                ),
            ),
            ("company".into(), Filter::string("")),
        ]),
        ..ListSpec::default()
    }
    .shared()
    .expect("sales list spec")
});

fn list(q: &HashMap<String, String>) -> Result<ListState> {
    ListState::parse(q, SPEC.clone()).map_err(|_| Error::Invalid)
}

pub(super) fn grid_table(kind: &str) -> &'static str {
    match kind {
        "quotation" => "commerce_sales_quotations",
        "delivery" => "commerce_sales_deliveries",
        "return" => "commerce_sales_returns",
        _ => "commerce_sales_orders",
    }
}

pub(super) struct DocPanel {
    pub(super) slot: &'static str,
    pub(super) spec: PanelSpec,
}

pub(super) struct DocState {
    pub(super) sales: Arc<Sales>,
    pub(super) currencies: Arc<bilibi_currency::Currencies>,
    pub(super) products: Arc<bilibi_product::Products>,
    pub(super) records: Arc<bilibi_records::Records>,
    pub(super) parties: Arc<bilibi_tenancy::PartyProofs>,
    pub(super) custom_fields: Arc<CustomFields>,
    pub(super) dropped: Option<String>,
    pub(super) contracts: Arc<PageContracts>,
    pub(super) currency_choices: Vec<Choice>,
    /// Decimal places of the open document's currency.
    pub(super) places: u32,
    pub(super) incoterm_choices: Vec<Choice>,
    pub(super) payment_term_choices: Vec<Choice>,
    pub(super) incoterms: Vec<Incoterm>,
    pub(super) payment_terms: Vec<PaymentTerm>,
    pub(super) line_tax: super::documents_pickers::LineTaxState,
    pub(super) line_prices: super::documents_pricing::LinePriceState,
    pub(super) grid_generation: u64,
    pub(super) tax_codes: Option<Vec<bilibi_ports::TaxCode>>,
    pub(super) custom_defs: Vec<Definition>,
    pub(super) create_custom_html: Vec<Html>,
    pub(super) detail_custom_facts: Vec<(String, String, Html)>,
    pub(super) margins: super::documents_margin::Margins,
    pub(super) draft_costs: crate::margin::CostCache,
    pub(super) pickers: Vec<Html>,
    pub(super) customer_picker: Html,
    pub(super) customer_display: Html,
    pub(super) directory: Arc<bilibi_principal_directory::PrincipalDirectory>,
    pub(super) invoice_receiver_mounted: bool,
    pub(super) invoice_allowed: bool,
    pub(super) invoice_blocked: bool,
    pub(super) invoice_draft: bool,
    pub(super) invoice_just_requested: bool,
    pub(super) invoice_document_id: Option<i64>,
    pub(super) invoice_notice: String,
    pub(super) invoice_watch: super::InvoiceWatch,
    pub(super) contact_picker: Html,
    pub(super) contact_detail_html: Html,
    pub(super) contact_query: String,
    pub(super) kind: &'static str,
    pub(super) id: Option<i64>,
    pub(super) framed: bool,
    pub(super) list: ListState,
    pub(super) columns: PageColumns,
    pub(super) display_policy: Arc<DisplayPolicy>,
    pub(super) locales: Arc<bilibi_locale::Locales>,
    pub(super) display: DisplayContext,
    /// Today where the person works, for a new document's pricing date.
    pub(super) today: String,
    pub(super) related: Option<(i64, String)>,
    /// Delivery orders opened from this sales order: id, number, status.
    pub(super) deliveries: Vec<(i64, String, String)>,
    pub(super) column_params: HashMap<String, String>,
    pub(super) columns_open: bool,
    pub(super) rows: Vec<Record>,
    pub(super) order_dates: HashMap<i64, String>,
    pub(super) record: Option<Record>,
    pub(super) fully_delivered: bool,
    pub(super) source: Option<Record>,
    pub(super) can_post_counter_sale: bool,
    pub(super) can_sell_on_account: bool,
    pub(super) can_return: bool,
    pub(super) undo_action: Html,
    pub(super) loaded_source_key: Option<(i64, i64)>,
    pub(super) source_requested: bool,
    pub(super) source_line_controls: Vec<Html>,
    pub(super) lot_catalog: HashMap<i64, Vec<super::documents_lots::LotCandidate>>,
    pub(super) lot_modal: super::documents_lot_modal::LotModalState,
    pub(super) history: Vec<Value>,
    pub(super) manage: bool,
    pub(super) confirm: bool,
    pub(super) editing: bool,
    pub(super) previewing: bool,
    /// Grid lines the last save refused, and the revision they were typed on.
    pub(super) refused_lines: Option<(i64, Vec<Value>)>,
    pub(super) form: HashMap<String, String>,
    pub(super) line_count: usize,
    pub(super) flash: Option<(StatusKind, String)>,
    pub(super) errors: BTreeMap<String, Vec<String>>,
    pub(super) statuses: CommitStates,
    pub(super) custom_ref_queries: HashMap<String, String>,
    pub(super) pending: Option<(String, String, Value)>,
    pub(super) redirect: Option<String>,
    pub(super) total: u64,
    pub(super) companies: Vec<crate::companies::Company>,
    pub(super) customer_names: HashMap<String, String>,
    pub(super) company_touched: bool,
    pub(super) available_panels: Vec<RecordPanel>,
    pub(super) panels: Vec<DocPanel>,
    pub(super) email: super::documents_email::EmailState,
    item_view: Option<Html>,
    pub(super) counter: super::counter::CounterState,
}

impl DocState {
    pub(super) fn new(
        p: &Pages,
        op: &str,
        params: &HashMap<String, String>,
        q: &HashMap<String, String>,
        framed: bool,
    ) -> Result<Self> {
        let k = kind_from_op(op);
        let id = params::positive_id(params.get("id").map(String::as_str));
        let cols = if k == "delivery" {
            vec![
                ("customer", "Customer"),
                ("company", "Company"),
                ("code", "Number"),
                ("order", "Sales order"),
                ("status", "Status"),
            ]
        } else if k == "return" {
            vec![
                ("customer", "Customer"),
                ("company", "Company"),
                ("code", "Number"),
                ("order", "Sales order"),
                ("total", "Total"),
                ("status", "Status"),
            ]
        } else if k == "order" {
            vec![
                ("customer", "Customer"),
                ("company", "Company"),
                ("code", "Number"),
                ("order_date", "Order date"),
                ("total", "Total"),
                ("status", "Status"),
                ("delivery", "Delivery"),
            ]
        } else {
            vec![
                ("customer", "Customer"),
                ("company", "Company"),
                ("code", "Number"),
                ("total", "Total"),
                ("status", "Status"),
            ]
        };
        let preload_order = matches!(k, "delivery" | "return") && q.contains_key("order_number");
        Ok(Self {
            sales: p.sales.clone(),
            currencies: p.currencies.clone(),
            products: p.products.clone(),
            records: p.records.clone(),
            parties: p.parties.clone(),
            custom_fields: p.custom_fields.clone(),
            dropped: q
                .get(bilibi_records::DROP_PARAM)
                .filter(|_| id.is_none() && !matches!(k, "delivery" | "return"))
                .cloned(),
            margins: Default::default(),
            draft_costs: Default::default(),
            pickers: Vec::new(),
            customer_picker: Html::EMPTY,
            customer_display: Html::EMPTY,
            directory: p.directory.clone(),
            invoice_receiver_mounted: false,
            invoice_allowed: false,
            invoice_blocked: false,
            invoice_draft: false,
            invoice_just_requested: false,
            invoice_document_id: None,
            invoice_notice: String::new(),
            invoice_watch: super::InvoiceWatch::default(),
            contact_picker: Html::EMPTY,
            contact_detail_html: Html::EMPTY,
            contact_query: String::new(),
            currency_choices: Vec::new(),
            places: 0,
            incoterm_choices: Vec::new(),
            payment_term_choices: Vec::new(),
            incoterms: Vec::new(),
            payment_terms: Vec::new(),
            line_tax: Default::default(),
            line_prices: Default::default(),
            grid_generation: 0,
            tax_codes: None,
            custom_defs: Vec::new(),
            create_custom_html: Vec::new(),
            detail_custom_facts: Vec::new(),
            contracts: p.contracts.clone(),
            kind: k,
            id,
            framed,
            list: list(q)?,
            companies: Vec::new(),
            customer_names: HashMap::new(),
            company_touched: q.contains_key("company"),
            columns: PageColumns::mount(
                p.views.clone(),
                grid_table(k),
                cols.into_iter()
                    .map(|(k, l)| BuiltinColumn::new(k, l))
                    .collect(),
            )
            .and_then(|columns| columns.with_record_slots(documents_view::document_fields()))
            .map_err(|_| Error::Internal)?,
            display_policy: p.display.clone(),
            locales: p.locales.clone(),
            display: DisplayContext::anonymous(),
            today: String::new(),
            related: None,
            deliveries: Vec::new(),
            column_params: q.clone(),
            columns_open: false,
            rows: vec![],
            order_dates: HashMap::new(),
            record: None,
            fully_delivered: false,
            source: None,
            can_post_counter_sale: false,
            can_sell_on_account: false,
            can_return: false,
            undo_action: Html::EMPTY,
            loaded_source_key: None,
            source_requested: preload_order,
            source_line_controls: Vec::new(),
            lot_catalog: HashMap::new(),
            lot_modal: super::documents_lot_modal::LotModalState::default(),
            history: vec![],
            manage: false,
            confirm: false,
            editing: preload_order,
            previewing: false,
            refused_lines: None,
            form: q
                .get("order_number")
                .map(|n| HashMap::from([("order_number".into(), n.clone())]))
                .unwrap_or_default(),
            line_count: 1,
            flash: None,
            errors: BTreeMap::new(),
            statuses: CommitStates::default(),
            custom_ref_queries: HashMap::new(),
            pending: None,
            redirect: None,
            total: 0,
            available_panels: p.panels.clone(),
            panels: Vec::new(),
            email: super::documents_email::EmailState::default(),
            item_view: None,
            counter: super::counter::CounterState::new(q),
        })
    }

    pub(super) fn heading(&self) -> String {
        self.record.as_ref().map_or_else(
            || title_for_kind(self.kind).into(),
            |r| {
                format!(
                    "{} #{}",
                    match self.kind {
                        "quotation" => "Quotation",
                        "delivery" => "Delivery order",
                        "return" => "Sales return",
                        _ => "Sales order",
                    },
                    r.code
                )
            },
        )
    }

    pub(super) fn selected_companies(&self) -> Vec<String> {
        let mut selected = Vec::new();
        if let Some(raw) = self.list.filters.get("company") {
            for part in raw.split(',') {
                if let Ok(id) = part.trim().parse::<i64>() {
                    if id > 0 && self.companies.iter().any(|company| company.id == id) {
                        let key = id.to_string();
                        if !selected.contains(&key) {
                            selected.push(key);
                        }
                    }
                }
            }
        }
        selected
    }

    fn listed_companies(&self) -> Vec<i64> {
        let selected: Vec<i64> = self
            .selected_companies()
            .into_iter()
            .filter_map(|id| id.parse::<i64>().ok())
            .collect();
        if !selected.is_empty() {
            selected
        } else {
            self.companies
                .iter()
                .map(|company| company.id)
                .filter(|id| *id > 0)
                .collect()
        }
    }

    pub(super) fn writing_company(&self, scope: &Scope) -> Option<i64> {
        if let Some(r) = &self.record {
            return Some(r.company_id);
        }
        let allowed = |id: i64| id > 0 && self.companies.iter().any(|company| company.id == id);
        self.form
            .get("company_id")
            .and_then(|value| value.parse().ok())
            .filter(|id| allowed(*id))
            .or_else(|| current_company(scope).filter(|id| allowed(*id)))
            .or_else(|| {
                self.list
                    .filters
                    .get("company")
                    .and_then(|value| value.parse().ok())
                    .filter(|id| allowed(*id))
            })
    }

    pub(super) async fn load_rights(
        &mut self,
        client: &(impl tokio_postgres::GenericClient + Sync),
        scope: &Scope,
        company: Option<i64>,
    ) -> Result<()> {
        let allowed = match company {
            Some(id) => {
                bilibi_authz::effective_grants_in_company(client, scope, Some(id))
                    .await?
                    .allowed
            }
            None => Default::default(),
        };
        self.can_return = allowed.contains(crate::RETURNS_MANAGE);
        self.manage = if self.kind == "return" {
            self.can_return
        } else {
            allowed.contains(MANAGE)
        };
        self.confirm = allowed.contains(CONFIRM);
        Ok(())
    }

    pub(super) async fn load(&mut self, db: &mut Db, s: &Scope) -> Result<()> {
        let c = db.get().await?;
        self.companies = crate::companies::allowed(&**c, s, VIEW).await?;
        self.today = bilibi_datetime::company_today(&**c, s, s.current_company())
            .await?
            .to_string();
        let allowed: Vec<i64> = self.companies.iter().map(|company| company.id).collect();
        let locale = self.locales.resolve(&**c, s, None).await?.locale;
        self.display = self.display_policy.display(&**c, s, None, locale).await?;
        self.item_view = None;
        if self.by_item() {
            self.item_view = Some(super::by_item::view(self, &**c, s).await?);
            return Ok(());
        }
        self.currency_choices = self.currencies.choices(&**c, s).await?;
        self.prefill_currency(&**c, s).await?;
        if let Some(rt) = custom::record_type(self.kind) {
            self.custom_defs = self.custom_fields.active(&**c, s, rt).await?;
        } else {
            self.custom_defs.clear();
        }

        if !self.columns_open {
            self.columns.from_params(db, s, &self.column_params).await?;
            self.columns_open = true;
        }
        self.columns.refresh_views(db, s).await?;

        let c = db.get().await?;
        let company = if let Some(id) = self.id {
            Some(
                crate::companies::document_company(&**c, s.tenant(), self.kind, id, &allowed)
                    .await?
                    .ok_or(Error::NotFound)?,
            )
        } else {
            let raw = self
                .list
                .filters
                .get("company")
                .map(String::as_str)
                .unwrap_or("");
            let selected = crate::companies::pick_company(
                self.company_touched,
                raw,
                current_company(s),
                &allowed,
            );
            if matches!(self.kind, "delivery" | "return")
                && self.source_requested
                && self.company_touched
                && !self.form.contains_key("company_id")
            {
                let issuer = selected.ok_or(Error::NotFound)?;
                self.form.insert("company_id".into(), issuer.to_string());
            }
            self.list.filters.insert(
                "company".into(),
                selected.map(|id| id.to_string()).unwrap_or_default(),
            );
            self.company_touched = true;
            selected.filter(|id| *id > 0)
        };
        let grant_company = company.filter(|id| *id > 0);
        self.load_rights(&**c, s, grant_company).await?;
        if self.kind == "return" && self.editing && !self.can_return {
            self.editing = false;
            self.source_requested = false;
            self.flash = Some((
                StatusKind::Error,
                "Ask someone with sales returns access to record this return.".into(),
            ));
        }

        let term_company = if self.editing {
            self.writing_company(s).or(grant_company)
        } else {
            grant_company.or_else(|| self.writing_company(s))
        };
        if let Some(co) = term_company {
            if matches!(self.kind, "quotation" | "order") {
                self.incoterms = catalog::list_incoterms(&**c, s.tenant(), co, false).await?;
                self.payment_terms =
                    catalog::list_payment_terms(&**c, s.tenant(), co, false).await?;
                self.incoterm_choices = self
                    .incoterms
                    .iter()
                    .map(|t| Choice::new(&t.description, &t.code).detail(&t.code))
                    .collect();
                self.payment_term_choices = self
                    .payment_terms
                    .iter()
                    .map(|t| Choice::new(&t.description, &t.code).detail(&t.code))
                    .collect();
            }
        }

        if let Some(id) = self.id {
            let company = company.ok_or(Error::NotFound)?;
            let record = self.sales.get(db, s, company, self.kind, id).await?;
            let c = db.get().await?;
            if self.kind == "quotation" {
                self.today = crate::prepare::today(&**c, s, company).await?;
            }
            self.related = match self.kind {
                "quotation" if record.status == "accepted" => c.query_opt(
                    "SELECT id, number::text FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order' AND quotation_id=$3",
                    &[&s.tenant(), &company, &id],
                ).await?,
                "order" => c.query_opt(
                    "SELECT q.id, q.number::text FROM commerce_sales_documents o JOIN commerce_sales_documents q
                       ON q.tenant_id=o.tenant_id AND q.company_id=o.company_id AND q.id=o.quotation_id AND q.kind='quotation'
                     WHERE o.tenant_id=$1 AND o.company_id=$2 AND o.kind='order' AND o.id=$3",
                    &[&s.tenant(), &company, &id],
                ).await?,
                _ => None,
            }.map(|row| Ok::<_,Error>((row.try_get(0)?, row.try_get(1)?))).transpose()?;
            self.deliveries = if self.kind == "order" {
                c.query(
                    "SELECT id, number::text, status FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='delivery' AND (facts->>'order_id')::bigint=$3 ORDER BY number",
                    &[&s.tenant(), &company, &id],
                )
                .await?
                .iter()
                .map(|row| {
                    Ok::<_, Error>((row.try_get(0)?, row.try_get(1)?, row.try_get(2)?))
                })
                .collect::<Result<Vec<_>>>()?
            } else {
                Vec::new()
            };
            self.places = self
                .currencies
                .get(&**c, s, text(&record.facts, "currency_code"))
                .await?
                .map_or(0, |currency| currency.minor_units);
            self.fully_delivered = self.kind == "order"
                && record.status == "confirmed"
                && record.facts["lines"].as_array().is_some_and(|lines| {
                    !lines.is_empty()
                        && lines.iter().all(|l| {
                            Decimal::from_str(text(l, "remaining"))
                                .is_ok_and(|rem| rem <= Decimal::ZERO)
                        })
                });
            let (held, is_operator, is_owner) = {
                let c = db.get().await?;
                let held = bilibi_authz::effective_capabilities(&**c, s).await?;
                let is_operator = match bilibi_tenancy::prove_operator(&**c, s).await {
                    Ok(_) => true,
                    Err(Error::Forbidden) => false,
                    Err(error) => return Err(error),
                };
                let is_owner = match bilibi_tenancy::prove_owner(&**c, s).await {
                    Ok(_) => true,
                    Err(Error::Forbidden) => false,
                    Err(error) => return Err(error),
                };
                (held, is_operator, is_owner)
            };
            let viewer = Viewer {
                capabilities: &held,
                operator: is_operator,
                owner: is_owner,
            };
            self.panels = select_panels(&self.available_panels, &record, |panel| {
                panel.access.admits(&viewer)
            });
            self.customer_names.clear();
            let customer_code = text(&record.facts, "customer_code").to_owned();
            if !customer_code.is_empty() {
                let c = db.get().await?;
                if let Ok(found) = self
                    .parties
                    .parties_by_codes(&**c, s, &[customer_code])
                    .await
                {
                    for party in found {
                        self.customer_names.entry(party.code).or_insert(party.name);
                    }
                }
            }
            if matches!(record.kind.as_str(), "quotation" | "order") {
                let c = db.get().await?;
                self.invoice_receiver_mounted = crate::invoice::receiver_mounted();
                let compatible = crate::invoice::accepts_requests();
                self.invoice_allowed = self.invoice_receiver_mounted
                    && compatible
                    && crate::invoice::allowed(&**c, s, record.company_id)
                        .await
                        .map_err(|_| Error::Internal)?;
                let link = crate::invoice::link(&**c, s.tenant(), record.company_id, record.id)
                    .await
                    .map_err(|_| Error::Internal)?;
                self.invoice_watch
                    .set_waiting(link.requested && link.document_id.is_none());
                self.invoice_draft = link.requested;
                self.invoice_document_id = link.document_id;
                self.invoice_blocked = link.blocked;
                self.invoice_notice = if self.invoice_receiver_mounted
                    && !compatible
                    && link.requested
                    && link.document_id.is_none()
                {
                    "Ask your administrator to update Finance and replay the invoice request in Events.".to_owned()
                } else {
                    link.notice.unwrap_or_default()
                };
                if self.invoice_just_requested {
                    if link.document_id.is_some() {
                        self.invoice_just_requested = false;
                        self.flash = Some((StatusKind::Success, "Invoice linked.".into()));
                    } else if !link.requested {
                        self.invoice_just_requested = false;
                        self.flash = None;
                    }
                }
            } else {
                self.invoice_receiver_mounted = false;
                self.invoice_allowed = false;
                self.invoice_blocked = false;
                self.invoice_draft = false;
                self.invoice_just_requested = false;
                self.invoice_document_id = None;
                self.invoice_notice.clear();
            }
            self.record = Some(record);
            self.history = self.sales.history(db, s, company, id).await?;
            self.load_quotation_mail(db, s, company, id).await?;
        } else {
            self.panels.clear();
            let listed = self.listed_companies();
            let status = self.list.filters.get("status").cloned().unwrap_or_default();
            self.rows = self
                .sales
                .list(
                    db,
                    s,
                    &listed,
                    self.kind,
                    &self.list.search,
                    &status,
                    self.list.page_size as i64,
                    self.list.offset().min(i64::MAX as u64) as i64,
                )
                .await?;
            let c = db.get().await?;
            self.total = crate::store::count(
                &**c,
                s.tenant(),
                &listed,
                self.kind,
                &self.list.search,
                &status,
            )
            .await? as u64;
            if self
                .list
                .clamp_to_last_page(self.total.div_ceil(self.list.page_size), true)
            {
                self.rows = self
                    .sales
                    .list(
                        db,
                        s,
                        &listed,
                        self.kind,
                        &self.list.search,
                        &status,
                        self.list.page_size as i64,
                        self.list.offset().min(i64::MAX as u64) as i64,
                    )
                    .await?;
            }
            if self.kind == "order" {
                let c = db.get().await?;
                crate::delivery::list_progress(&**c, s, &mut self.rows).await?;
                // A converted order keeps the quotation's price date, even months later.
                let ids: Vec<_> = self
                    .rows
                    .iter()
                    .filter(|r| !crate::external::is_marked(r))
                    .map(|r| r.id)
                    .collect();
                self.order_dates = c.query(
                    "SELECT document_id, ((min(recorded_at) AT TIME ZONE 'UTC') AT TIME ZONE $4)::date::text
                     FROM commerce_sales_history WHERE tenant_id=$1 AND company_id=ANY($2)
                       AND document_id=ANY($3) AND from_status IS NULL GROUP BY document_id",
                    &[&s.tenant(), &listed, &ids, &self.display.timezone],
                ).await?.iter().map(|row| Ok((row.try_get(0)?, row.try_get(1)?))).collect::<Result<_>>()?;
            }
            self.customer_names.clear();
            let codes: Vec<String> = self
                .rows
                .iter()
                .map(|r| text(&r.facts, "customer_code").to_owned())
                .filter(|code| !code.is_empty())
                .collect();
            if !codes.is_empty() {
                let c = db.get().await?;
                if let Ok(found) = self.parties.parties_by_codes(&**c, s, &codes).await {
                    for party in found {
                        self.customer_names.entry(party.code).or_insert(party.name);
                    }
                }
            }
            self.columns
                .load(
                    db,
                    s,
                    &self.rows.iter().map(|r| json!(r.id)).collect::<Vec<_>>(),
                    &self.display,
                )
                .await?;
        }

        if self.editing && !self.form.contains_key("company_id") {
            if let Some(id) = self.writing_company(s) {
                self.form.insert("company_id".into(), id.to_string());
            }
        }
        if matches!(self.kind, "delivery" | "return")
            && self.editing
            && self.source_requested
            && self.source.is_none()
        {
            self.source_requested = false;
            if let Some(number) = self
                .form
                .get("order_number")
                .and_then(|v| v.parse::<i64>().ok())
            {
                if let Some(company) = self.writing_company(s) {
                    let c = db.get().await?;
                    let row = c
                        .query_opt(
                            "SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order' AND number=$3 AND status='confirmed'",
                            &[&s.tenant(), &company, &number],
                        )
                        .await?;
                    if let Some(row) = row {
                        let record = self.sales.get(db, s, company, "order", row.get(0)).await?;
                        let qty_field = if self.kind == "delivery" {
                            "available"
                        } else {
                            "returnable"
                        };
                        self.sync_loaded_source(company, &record, qty_field)?;
                        self.source = Some(record);
                    } else {
                        self.flash =
                            Some((StatusKind::Error, "Choose a confirmed sales order.".into()));
                    }
                }
            }
        }
        if let Some(text) = self.dropped.take() {
            self.receive_drop(db, s, &text).await?;
        }
        self.customer_surface(db, s).await?;
        self.fill_product_lines(db, s).await?;
        self.product_pickers(db, s).await?;
        self.contact_picker_load(db, s).await?;
        self.contact_detail_load(db, s).await?;
        self.name_actors(db, s).await?;
        self.load_counter(db, s).await?;
        self.undo_action = super::counter_view::undo_action(self, db, s).await?;
        // After receive_drop: a dropped customer opens the form during this load.
        self.can_post_counter_sale = false;
        self.can_sell_on_account = false;
        if matches!(self.kind, "quotation" | "order") && (self.editing || self.id.is_some()) {
            self.load_line_tax(db, s).await?;
        }
        if self.editing && self.kind == "order" {
            if let Some(company) = self.writing_company(s) {
                let c = db.get().await?;
                self.load_rights(&**c, s, Some(company)).await?;
                self.can_post_counter_sale = self.can_sell_at_counter();
                self.can_sell_on_account = self.can_post_counter_sale
                    && crate::counter_settings::can_sell_on_account(
                        &**c,
                        s,
                        company,
                        self.form.get("customer_kind").map_or("", String::as_str),
                        self.form.get("customer_code").map_or("", String::as_str),
                    )
                    .await
                    .map_err(|_| Error::Internal)?;
            }
        }
        self.margins = self.draft_margins(db, s).await?;
        self.load_delivery_lot_choices(db, s).await?;
        self.source_line_controls = self.render_create_delivery_lines(s)?;
        self.create_custom_html = if self.editing && !self.custom_defs.is_empty() {
            custom_ui::render_create_controls(
                &self.custom_fields,
                &self.records,
                db,
                s,
                &self.custom_defs,
                &self.form,
                &self.errors,
                self.framed,
            )
            .await?
        } else {
            Vec::new()
        };
        self.detail_custom_facts = if let Some(record) = &self.record {
            if !self.custom_defs.is_empty() {
                let editable = self.manage
                    && record.status == "draft"
                    && matches!(self.kind, "quotation" | "order")
                    && !crate::external::is_marked(record);
                custom_ui::render_detail_facts(
                    &self.custom_fields,
                    &self.records,
                    db,
                    s,
                    &self.display,
                    record.id,
                    record.revision,
                    self.kind,
                    &self.custom_defs,
                    &record.custom_fields,
                    &self.statuses,
                    &self.custom_ref_queries,
                    editable,
                    self.framed,
                )
                .await?
            } else {
                Vec::new()
            }
        } else {
            Vec::new()
        };
        Ok(())
    }

    pub(super) fn open_new(&mut self) {
        self.editing = true;
        self.form.clear();
        self.line_tax.clear();
        self.line_prices.clear();
        self.form.insert("price_on".into(), self.today.clone());
        self.errors.clear();
        self.line_count = 1;
        self.source = None;
        self.loaded_source_key = None;
        self.source_requested = false;
        self.source_line_controls.clear();
    }

    pub(super) fn view(&self) -> Result<Html> {
        if let Some(view) = &self.item_view {
            return Ok(view.clone());
        }
        documents_view::render_view(self)
    }
}

impl LiveState<Scope, Error> for DocState {
    fn panels(&self) -> Vec<PanelSpec> {
        self.panels.iter().map(|p| p.spec.clone()).collect()
    }

    fn subscriptions(&mut self) -> Vec<bilibi_ui::page::Subscription> {
        self.invoice_watch.subscriptions()
    }

    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            let mut events = Vec::new();
            match &r.input {
                LiveInput::Params(q) => {
                    self.company_touched = q.contains_key("company");
                    self.counter.set_tab(q);
                    self.list = list(q)?;
                    self.column_params = (*q).clone();
                    self.columns_open = false;
                }
                LiveInput::Event(v) if text(v, "type") == "save_grid_lines" => {
                    let saved = self.save_grid_lines(r.db, r.scope, r.credential, v).await?;
                    events.push((
                        "worksheet-save",
                        json!({"id": "document-lines", "saved": saved}),
                    ));
                }
                LiveInput::Event(v) => self.event(r.db, r.scope, r.credential, v).await?,
                _ => {}
            }
            self.load(r.db, r.scope).await?;
            let html = self.view()?.to_string();
            let redirect = self.redirect.take();
            let flash = redirect.as_ref().and_then(|_| self.flash.take());
            Ok(LiveBody {
                html,
                query: {
                    let mut q = self.list.to_params();
                    if self.by_item() {
                        q = self.column_params.clone();
                    } else {
                        q.extend(self.columns.params());
                    }
                    if self.counter.is_active(self.kind, self.id) {
                        q.insert("tab".into(), "counter".into());
                    }
                    q
                },
                redirect,
                flash,
                events,
                rows: self.rows.len(),
                ..LiveBody::default()
            })
        })
    }
}
