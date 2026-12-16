//! Company-maintained Incoterms and payment terms catalog pages.
use super::{clear_flash_only, contract_error_message, current_company, posted, render, Pages};
use crate::{
    catalog::{self, Incoterm, PaymentTerm},
    contributions::PAGES,
    prepare::text,
    MANAGE, VIEW,
};
use askama::Template;
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    *,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum TermsKind {
    Incoterms,
    PaymentTerms,
}

static TERMS_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
    ListSpec {
        filters: BTreeMap::from([
            ("company".into(), Filter::string("")),
            (
                "status".into(),
                Filter::one_of(&["active", "all"], "active"),
            ),
        ]),
        ..ListSpec::default()
    }
    .shared()
    .expect("terms list spec")
});

pub(super) struct TermsState {
    kind: TermsKind,
    contracts: Arc<PageContracts>,
    list: ListState,
    companies: Vec<crate::companies::Company>,
    company_touched: bool,
    selected_company: Option<i64>,
    manage: bool,
    incoterms: Vec<Incoterm>,
    payment_terms: Vec<PaymentTerm>,
    creating: bool,
    editing_payment: Option<(i64, i64)>,
    form: HashMap<String, String>,
    errors: BTreeMap<String, Vec<String>>,
    statuses: CommitStates,
    flash: Option<(StatusKind, String)>,
}

impl TermsState {
    pub(super) fn new(p: &Pages, kind: TermsKind, q: &HashMap<String, String>) -> Result<Self> {
        let list = ListState::parse(q, TERMS_SPEC.clone()).map_err(|_| Error::Invalid)?;
        Ok(Self {
            kind,
            contracts: p.contracts.clone(),
            list,
            companies: Vec::new(),
            company_touched: q.contains_key("company"),
            selected_company: None,
            manage: false,
            incoterms: Vec::new(),
            payment_terms: Vec::new(),
            creating: false,
            editing_payment: None,
            form: HashMap::new(),
            errors: BTreeMap::new(),
            statuses: CommitStates::default(),
            flash: None,
        })
    }

    pub(super) async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        let c = db.get().await?;
        self.companies = crate::companies::allowed(&**c, scope, VIEW).await?;
        let allowed: Vec<i64> = self.companies.iter().map(|co| co.id).collect();
        let raw = self
            .list
            .filters
            .get("company")
            .map(String::as_str)
            .unwrap_or("");
        let picked = crate::companies::pick_company(
            self.company_touched,
            raw,
            current_company(scope),
            &allowed,
        )
        .or_else(|| allowed.first().copied());
        self.selected_company = picked;
        self.list.filters.insert(
            "company".into(),
            picked.map(|id| id.to_string()).unwrap_or_default(),
        );
        self.company_touched = true;
        self.manage = match picked {
            Some(id) => crate::companies::holds(&**c, scope, id, MANAGE)
                .await
                .is_ok(),
            None => false,
        };
        let include_inactive = self.list.filters.get("status").map(String::as_str) == Some("all");
        let query = self.list.search.trim().to_ascii_lowercase();
        if let Some(co) = picked {
            match self.kind {
                TermsKind::Incoterms => {
                    let all =
                        catalog::list_incoterms(&**c, scope.tenant(), co, include_inactive).await?;
                    self.incoterms = all
                        .into_iter()
                        .filter(|item| {
                            query.is_empty()
                                || item.code.to_ascii_lowercase().contains(&query)
                                || item.description.to_ascii_lowercase().contains(&query)
                        })
                        .collect();
                }
                TermsKind::PaymentTerms => {
                    let all =
                        catalog::list_payment_terms(&**c, scope.tenant(), co, include_inactive)
                            .await?;
                    self.payment_terms = all
                        .into_iter()
                        .filter(|item| {
                            query.is_empty()
                                || item.code.to_ascii_lowercase().contains(&query)
                                || item.description.to_ascii_lowercase().contains(&query)
                        })
                        .collect();
                }
            }
        } else {
            self.incoterms.clear();
            self.payment_terms.clear();
        }
        Ok(())
    }

    async fn event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        if clear_flash_only(v) {
            self.flash = None;
            return Ok(());
        }
        match text(v, "type") {
            "filters" => {
                self.company_touched = true;
                self.list.apply_filters(
                    &params::form_values_checked(v, "filters", params::FIELD_LIMIT)
                        .map_err(Error::refused)?,
                );
            }
            "page" => self.list.put_page(Some(text(v, "page"))),
            "new" => {
                self.creating = true;
                self.editing_payment = None;
                self.form.clear();
                self.errors.clear();
                if self.kind == TermsKind::PaymentTerms {
                    self.form.insert("rule_kind".into(), "net_days".into());
                }
            }
            "edit_payment_term" => {
                let id = text(v, "value")
                    .parse::<i64>()
                    .map_err(|_| Error::Invalid)?;
                if let Some(co) = self.selected_company {
                    let c = db.get().await?;
                    if let Some(term) =
                        catalog::get_payment_term_by_id(&**c, scope.tenant(), co, id).await?
                    {
                        self.creating = false;
                        self.editing_payment = Some((term.id, term.revision));
                        self.errors.clear();
                        self.form.clear();
                        self.form.insert("description".into(), term.description);
                        self.form.insert("rule_kind".into(), term.rule_kind);
                        self.form.insert(
                            "net_days".into(),
                            term.net_days.map(|d| d.to_string()).unwrap_or_default(),
                        );
                    }
                }
            }
            "close" => {
                self.creating = false;
                self.editing_payment = None;
                self.errors.clear();
            }
            "draft" => {
                self.form = posted(v);
                self.errors.clear();
            }
            "save_incoterm" => {
                self.form = posted(v);
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let input = json!({
                    "company_id": co,
                    "code": self.form.get("code").cloned().unwrap_or_default(),
                    "description": self.form.get("description").cloned().unwrap_or_default(),
                });
                self.submit_form(
                    db,
                    scope,
                    credential,
                    "save_incoterm",
                    "commerce.sales.incoterm.save",
                    input,
                )
                .await?;
            }
            "save_incoterm_field" => {
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let code = text(v, "id");
                let submitted = v["value"].as_str().ok_or(Error::Invalid)?;
                let rev = v["version"]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .unwrap_or(0);
                let call = Call {
                    scope,
                    credential,
                    service: PAGES,
                    event: "save_incoterm_field",
                    contract: "commerce.sales.incoterm.save",
                };
                let input = json!({
                    "company_id": co,
                    "code": code,
                    "description": submitted,
                    "revision": rev,
                });
                let status = match self.contracts.submit(db, &call, input).await {
                    Ok(_) => CommitStatus::Saved,
                    Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                        let reasons: Vec<&str> =
                            fields.values().flatten().map(String::as_str).collect();
                        CommitStatus::refusal("Description", submitted, &reasons)
                    }
                    Err(e) => CommitStatus::Error(contract_error_message(&e)),
                };
                self.statuses.put(format!("incoterm-{code}"), status);
            }
            "toggle_incoterm" => {
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let code = text(v, "value");
                let c = db.get().await?;
                let Some(existing) = catalog::get_incoterm(&**c, scope.tenant(), co, code).await?
                else {
                    return Ok(());
                };
                let input = json!({
                    "company_id": co,
                    "code": existing.code,
                    "active": !existing.active,
                    "revision": existing.revision,
                });
                self.submit_toggle(
                    db,
                    scope,
                    credential,
                    "toggle_incoterm",
                    "commerce.sales.incoterm.set_active",
                    input,
                )
                .await?;
            }
            "create_payment_term" => {
                self.form = posted(v);
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let rule_kind = self
                    .form
                    .get("rule_kind")
                    .cloned()
                    .unwrap_or_else(|| "net_days".into());
                let mut input = json!({
                    "company_id": co,
                    "code": self.form.get("code").cloned().unwrap_or_default(),
                    "description": self.form.get("description").cloned().unwrap_or_default(),
                    "rule_kind": rule_kind,
                });
                if rule_kind == "net_days" {
                    let days = self
                        .form
                        .get("net_days")
                        .and_then(|s| s.trim().parse::<i64>().ok());
                    input["net_days"] = json!(days);
                }
                self.submit_form(
                    db,
                    scope,
                    credential,
                    "create_payment_term",
                    "commerce.sales.payment_term.create",
                    input,
                )
                .await?;
            }
            "update_payment_term" => {
                self.form = posted(v);
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let Some((id, rev)) = self.editing_payment else {
                    return Ok(());
                };
                let rule_kind = self
                    .form
                    .get("rule_kind")
                    .cloned()
                    .unwrap_or_else(|| "net_days".into());
                let mut input = json!({
                    "company_id": co,
                    "id": id,
                    "revision": rev,
                    "description": self.form.get("description").cloned().unwrap_or_default(),
                    "rule_kind": rule_kind,
                });
                if rule_kind == "net_days" {
                    input["net_days"] = json!(self
                        .form
                        .get("net_days")
                        .and_then(|s| s.trim().parse::<i64>().ok()));
                } else {
                    input["net_days"] = Value::Null;
                }
                self.submit_form(
                    db,
                    scope,
                    credential,
                    "update_payment_term",
                    "commerce.sales.payment_term.update",
                    input,
                )
                .await?;
            }
            "toggle_payment_term" => {
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let id = text(v, "value")
                    .parse::<i64>()
                    .map_err(|_| Error::Invalid)?;
                let c = db.get().await?;
                let Some(existing) =
                    catalog::get_payment_term_by_id(&**c, scope.tenant(), co, id).await?
                else {
                    return Ok(());
                };
                let input = json!({
                    "company_id": co,
                    "id": existing.id,
                    "revision": existing.revision,
                    "active": !existing.active,
                });
                self.submit_toggle(
                    db,
                    scope,
                    credential,
                    "toggle_payment_term",
                    "commerce.sales.payment_term.set_active",
                    input,
                )
                .await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn submit_form(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        input: Value,
    ) -> Result<()> {
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        };
        match self.contracts.submit(db, &call, input).await {
            Ok(_) => {
                self.flash = Some((StatusKind::Success, "Saved.".into()));
                self.creating = false;
                self.editing_payment = None;
                self.errors.clear();
                self.form.clear();
            }
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                self.errors = fields;
                self.flash = Some((
                    StatusKind::Error,
                    "The record was not saved. Check the fields below.".into(),
                ));
            }
            Err(e) => {
                self.flash = Some((
                    StatusKind::Error,
                    format!("The record was not saved. {}", contract_error_message(&e)),
                ));
            }
        }
        Ok(())
    }

    async fn submit_toggle(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        event: &str,
        contract: &'static str,
        input: Value,
    ) -> Result<()> {
        let call = Call {
            scope,
            credential,
            service: PAGES,
            event,
            contract,
        };
        match self.contracts.submit(db, &call, input).await {
            Ok(_) => self.flash = Some((StatusKind::Success, "Saved.".into())),
            Err(e) => self.flash = Some((StatusKind::Error, contract_error_message(&e))),
        }
        Ok(())
    }

    fn field(&self, key: &str, label: &str) -> Field {
        Field::in_form("form", key)
            .label(label)
            .value(self.form.get(key).cloned().unwrap_or_default())
            .errors(self.errors.get(key).cloned().unwrap_or_default())
    }

    pub(super) fn view(&self) -> Result<Html> {
        let mut flash = NO_FLASH;
        if let Some((kind, msg)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = msg,
                _ => flash.error = msg,
            }
        }
        let mut company_choices = Vec::new();
        for co in &self.companies {
            company_choices.push(Choice::new(&co.name, co.id.to_string()));
        }
        let controls = vec![
            ToolbarControl::search(
                "terms-search",
                "search",
                "Search",
                &self.list.search,
                "Code or description",
            ),
            ToolbarControl::select(
                "terms-company",
                "company",
                "Company",
                self.list.filters.get("company").map_or("", String::as_str),
                company_choices,
            ),
            ToolbarControl::select(
                "terms-status",
                "status",
                "Status",
                self.list
                    .filters
                    .get("status")
                    .map_or("active", String::as_str),
                vec![Choice::new("Active", "active"), Choice::new("All", "all")],
            ),
        ];
        let toolbar = render(&FilterToolbar::new("terms-filters", controls))?;

        let (title, noun, create_event, body) = match self.kind {
            TermsKind::Incoterms => {
                let mut cols = vec![
                    FlexColumn::new("code", "code", "Code"),
                    FlexColumn::new("description", "description", "Description"),
                    FlexColumn::new("source", "source", "Source"),
                    FlexColumn::new("active", "active", "Active"),
                ];
                if !self.manage {
                    cols.pop();
                }
                let rows = self
                    .incoterms
                    .iter()
                    .map(|item| {
                        let mut desc_field = InlineField::new(
                            format!("incoterm-{}", item.code),
                            "description",
                            format!("Edit {}", item.code),
                            item.description.clone(),
                        )
                        .version(item.revision)
                        .status(self.statuses.get(&format!("incoterm-{}", item.code)));
                        desc_field.id_value = item.code.clone();
                        desc_field.save_event = "save_incoterm_field".into();
                        desc_field.editable = self.manage;

                        let toggle = render(&Toggle {
                            on: item.active,
                            label: "Active",
                            id: &format!("incoterm-active-{}", item.code),
                            event: "toggle_incoterm",
                            name: "value",
                            value: &item.code,
                            disabled: !self.manage,
                        })?;
                        let mut row = FlexRow::new(item.code.clone())
                            .slot("code", Html::text(&item.code))
                            .slot("description", render(&InlineEdit { field: desc_field })?)
                            .slot(
                                "source",
                                Html::text(if item.standard { "ICC 2020" } else { "Company" }),
                            );
                        if self.manage {
                            row = row.slot("active", toggle);
                        }
                        Ok(row)
                    })
                    .collect::<Result<Vec<_>>>()?;
                let mut table = FlexTable::new("incoterms-table", cols, rows);
                table.caption = "Incoterms";
                table.framed = false;
                if self.incoterms.is_empty() {
                    table.empty = Some(TableEmpty::State(EmptyState::missing(
                        "No Incoterms match",
                        "Add a custom Incoterm or clear the filters.",
                    )));
                }
                ("Incoterms", "Incoterm", "save_incoterm", render(&table)?)
            }
            TermsKind::PaymentTerms => {
                let mut cols = vec![
                    FlexColumn::new("code", "code", "Code"),
                    FlexColumn::new("description", "description", "Description"),
                    FlexColumn::new("rule", "rule", "Due-date rule"),
                ];
                if self.manage {
                    cols.push(FlexColumn::new("active", "active", "Active"));
                    cols.push(FlexColumn::new("actions", "actions", "Actions"));
                }
                let rows = self
                    .payment_terms
                    .iter()
                    .map(|item| {
                        let mut row = FlexRow::new(item.id.to_string())
                            .slot("code", Html::text(&item.code))
                            .slot("description", Html::text(&item.description))
                            .slot("rule", Html::text(&item.rule_label()));
                        if self.manage {
                            let id_str = item.id.to_string();
                            let toggle = render(&Toggle {
                                on: item.active,
                                label: "Active",
                                id: &format!("payment-active-{}", item.id),
                                event: "toggle_payment_term",
                                name: "value",
                                value: &id_str,
                                disabled: false,
                            })?;
                            let edit_id = format!("payment-edit-{}", item.id);
                            let mut edit = IconButton::new("edit", "Edit payment term");
                            edit.id = &edit_id;
                            edit.event = "edit_payment_term";
                            edit.name = "value";
                            edit.value = &id_str;
                            row = row.slot("active", toggle).slot("actions", render(&edit)?);
                        }
                        Ok(row)
                    })
                    .collect::<Result<Vec<_>>>()?;
                let mut table = FlexTable::new("payment-terms-table", cols, rows);
                table.caption = "Payment terms";
                table.framed = false;
                if self.payment_terms.is_empty() {
                    table.empty = Some(TableEmpty::State(EmptyState::missing(
                        "No payment terms yet",
                        "Add the company's first payment term.",
                    )));
                }
                (
                    "Payment terms",
                    "Payment term",
                    "create_payment_term",
                    render(&table)?,
                )
            }
        };

        let mut form_fields = Vec::new();
        let form_event;
        let form_title;
        if self.editing_payment.is_some() {
            form_title = "Edit payment term";
            form_event = "update_payment_term";
            form_fields.push(self.field("description", "Description").required());
            form_fields.push(
                self.field("rule_kind", "Due-date rule")
                    .kind(InputKind::Select)
                    .required()
                    .options(vec![
                        Choice::new("Net days", "net_days"),
                        Choice::new("Against document", "against_document"),
                    ]),
            );
            if self.form.get("rule_kind").map(String::as_str) != Some("against_document") {
                form_fields.push(
                    self.field("net_days", "Net days")
                        .hint("Enter 0 for due on receipt, or number of days after invoice."),
                );
            }
        } else {
            form_title = match self.kind {
                TermsKind::Incoterms => "New Incoterm",
                TermsKind::PaymentTerms => "New payment term",
            };
            form_event = create_event;
            form_fields.push(
                self.field("code", "Code")
                    .required()
                    .hint("Short uppercase code, e.g. FOB, CIF, LC45."),
            );
            form_fields.push(self.field("description", "Description").required());
            if self.kind == TermsKind::PaymentTerms {
                form_fields.push(
                    self.field("rule_kind", "Due-date rule")
                        .kind(InputKind::Select)
                        .required()
                        .options(vec![
                            Choice::new("Net days", "net_days"),
                            Choice::new("Against document", "against_document"),
                        ]),
                );
                if self.form.get("rule_kind").map(String::as_str) != Some("against_document") {
                    form_fields.push(
                        self.field("net_days", "Net days")
                            .hint("Enter 0 for due on receipt, or number of days after invoice."),
                    );
                }
            }
        }

        let manage = self.manage && self.selected_company.is_some();
        let header_actions = if manage {
            render(&CreateButton {
                id: "terms-new",
                noun,
                event: "new",
                button_type: "button",
                ..CreateButton::default()
            })?
        } else {
            Html::EMPTY
        };

        render(&TermsView {
            title,
            header_actions,
            editing: self.creating || self.editing_payment.is_some(),
            form_title,
            form_event,
            flash,
            toolbar,
            body,
            fields: form_fields,
            errors: self.errors.values().flatten().cloned().collect(),
        })
    }
}

impl LiveState<Scope, Error> for TermsState {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match &r.input {
                LiveInput::Params(q) => {
                    self.company_touched = q.contains_key("company");
                    self.list =
                        ListState::parse(q, TERMS_SPEC.clone()).map_err(|_| Error::Invalid)?;
                }
                LiveInput::Event(v) => self.event(r.db, r.scope, r.credential, v).await?,
                _ => {}
            }
            self.load(r.db, r.scope).await?;
            Ok(LiveBody {
                html: self.view()?.to_string(),
                query: self.list.to_params(),
                ..LiveBody::default()
            })
        })
    }
}

#[derive(Template)]
#[template(path = "terms.html")]
struct TermsView<'a> {
    title: &'a str,
    header_actions: Html,
    editing: bool,
    form_title: &'a str,
    form_event: &'a str,
    flash: FlashMap<'a>,
    toolbar: Html,
    body: Html,
    fields: Vec<Field>,
    errors: Vec<String>,
}
