//! Customer price tiers and customer price groups page (`/commerce/customer-prices`).
use super::{clear_flash_only, contract_error_message, current_company, posted, render, Pages};
use crate::{
    catalog::{self, CustomerGroup, GroupMember, PriceTier},
    contributions::PAGES,
    prepare::text,
    MANAGE, VIEW,
};
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{DisplayContext, DisplayPolicy};
use bilibi_records::{Records, Reference};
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

static PRICING_SPEC: LazyLock<Arc<ListSpec>> = LazyLock::new(|| {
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
    .expect("pricing list spec")
});

pub(super) struct PricingState {
    contracts: Arc<PageContracts>,
    currencies: Arc<bilibi_currency::Currencies>,
    records: Arc<Records>,
    parties: Arc<bilibi_tenancy::PartyProofs>,
    display_policy: Arc<DisplayPolicy>,
    locales: Arc<bilibi_locale::Locales>,
    pub(super) display: DisplayContext,
    framed: bool,
    pub(super) tab: String,
    pub(super) list: ListState,
    pub(super) companies: Vec<crate::companies::Company>,
    company_touched: bool,
    pub(super) selected_company: Option<i64>,
    pub(super) manage: bool,
    pub(super) currency_choices: Vec<Choice>,
    /// Decimal places of each currency the price tiers use.
    places: HashMap<String, u32>,
    pub(super) tiers: Vec<PriceTier>,
    pub(super) product_pills: HashMap<i64, Html>,
    pub(super) customer_names: HashMap<(String, String), String>,
    pub(super) groups: Vec<CustomerGroup>,
    pub(super) selected_group_id: Option<i64>,
    pub(super) group_members: Vec<GroupMember>,
    pub(super) creating: bool,
    pub(super) editing_tier: Option<(i64, i64)>,
    pub(super) adding_member: bool,
    pub(super) picker_html: Html,
    pub(super) form: HashMap<String, String>,
    pub(super) errors: BTreeMap<String, Vec<String>>,
    pub(super) member_form: HashMap<String, String>,
    pub(super) member_errors: BTreeMap<String, Vec<String>>,
    pub(super) statuses: CommitStates,
    pub(super) flash: Option<(StatusKind, String)>,
}

impl PricingState {
    pub(super) fn new(p: &Pages, q: &HashMap<String, String>, framed: bool) -> Result<Self> {
        let list = ListState::parse(q, PRICING_SPEC.clone()).map_err(|_| Error::Invalid)?;
        let tab = match q.get("tab").map(String::as_str) {
            Some("groups") => "groups".into(),
            _ => "tiers".into(),
        };
        Ok(Self {
            contracts: p.contracts.clone(),
            currencies: p.currencies.clone(),
            records: p.records.clone(),
            parties: p.parties.clone(),
            display_policy: p.display.clone(),
            locales: p.locales.clone(),
            display: DisplayContext::anonymous(),
            framed,
            tab,
            list,
            companies: Vec::new(),
            company_touched: q.contains_key("company"),
            selected_company: None,
            manage: false,
            currency_choices: Vec::new(),
            places: HashMap::new(),
            tiers: Vec::new(),
            product_pills: HashMap::new(),
            customer_names: HashMap::new(),
            groups: Vec::new(),
            selected_group_id: None,
            group_members: Vec::new(),
            creating: false,
            editing_tier: None,
            adding_member: false,
            picker_html: Html::EMPTY,
            form: HashMap::new(),
            errors: BTreeMap::new(),
            member_form: HashMap::new(),
            member_errors: BTreeMap::new(),
            statuses: CommitStates::default(),
            flash: None,
        })
    }

    pub(super) fn customer_name(&self, kind: Option<&str>, code: Option<&str>) -> &str {
        match (kind, code) {
            (Some(k), Some(c)) => self
                .customer_names
                .get(&(k.to_owned(), c.to_owned()))
                .map(String::as_str)
                .unwrap_or(""),
            _ => "",
        }
    }

    pub(super) fn places_of(&self, currency: &str) -> u32 {
        self.places.get(currency).copied().unwrap_or(0)
    }

    pub(super) async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        let c = db.get().await?;
        self.companies = crate::companies::allowed(&**c, scope, VIEW).await?;
        let allowed: Vec<i64> = self.companies.iter().map(|co| co.id).collect();
        let locale = self.locales.resolve(&**c, scope, None).await?.locale;
        self.display = self
            .display_policy
            .display(&**c, scope, None, locale)
            .await?;
        self.currency_choices = self.currencies.choices(&**c, scope).await?;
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
        self.customer_names.clear();
        if let Some(co) = picked {
            self.groups =
                catalog::list_customer_groups(&**c, scope.tenant(), co, include_inactive).await?;
            let all_tiers =
                catalog::list_price_tiers(&**c, scope.tenant(), co, None, "", include_inactive)
                    .await?;
            for tier in &all_tiers {
                if !self.places.contains_key(&tier.currency_code) {
                    if let Some(currency) = self
                        .currencies
                        .get(&**c, scope, &tier.currency_code)
                        .await?
                    {
                        self.places.insert(currency.code, currency.minor_units);
                    }
                }
            }
            if let Some(gid) = self.selected_group_id {
                if self.groups.iter().any(|g| g.id == gid) {
                    self.group_members =
                        catalog::list_group_members(&**c, scope.tenant(), co, gid).await?;
                } else {
                    self.selected_group_id = None;
                    self.adding_member = false;
                    self.group_members.clear();
                }
            } else {
                self.adding_member = false;
                self.group_members.clear();
            }
            let mut codes: Vec<String> = all_tiers
                .iter()
                .filter_map(|t| t.customer_code.as_deref())
                .chain(self.group_members.iter().map(|m| m.customer_code.as_str()))
                .filter(|code| !code.is_empty())
                .map(str::to_owned)
                .collect();
            codes.sort_unstable();
            codes.dedup();
            if !codes.is_empty() {
                if let Ok(found) = self.parties.parties_by_codes(&**c, scope, &codes).await {
                    for party in found {
                        self.customer_names
                            .entry((party.record_kind().to_owned(), party.code))
                            .or_insert(party.name);
                    }
                }
            }
            self.tiers = all_tiers
                .into_iter()
                .filter(|t| {
                    query.is_empty()
                        || [
                            t.customer_code.as_deref(),
                            Some(self.customer_name(
                                t.customer_kind.as_deref(),
                                t.customer_code.as_deref(),
                            )),
                            t.group_code.as_deref(),
                            t.group_name.as_deref(),
                            Some(t.currency_code.as_str()),
                        ]
                        .into_iter()
                        .flatten()
                        .any(|s| s.to_ascii_lowercase().contains(&query))
                })
                .collect();
        } else {
            self.groups.clear();
            self.tiers.clear();
            self.group_members.clear();
        }

        self.product_pills.clear();
        let mut prod_ids: Vec<i64> = self.tiers.iter().map(|t| t.product_id).collect();
        prod_ids.sort_unstable();
        prod_ids.dedup();
        if !prod_ids.is_empty() {
            let refs: Vec<Reference> = prod_ids
                .iter()
                .map(|id| Reference::new("product", id.to_string()))
                .collect();
            let resolved = self.records.resolve(db, scope, &refs).await?;
            for (pid, res) in prod_ids.into_iter().zip(resolved) {
                let cell = super::pricing_view::render_product_cell(pid, &res, self.framed)?;
                self.product_pills.insert(pid, cell);
            }
        }

        self.picker_html = Html::EMPTY;
        if self.creating && self.tab == "tiers" {
            let search = self
                .form
                .get("product_id_search")
                .cloned()
                .unwrap_or_default();
            let chosen = self.form.get("product_id").cloned();
            let selected = if let Some(val) = chosen.as_deref() {
                if let Some(id) = val
                    .strip_prefix("product:")
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                {
                    let resolved = self
                        .records
                        .resolve(db, scope, &[Reference::new("product", id.to_string())])
                        .await?;
                    resolved.into_iter().next().map(|r| {
                        (
                            val.to_owned(),
                            r.pill("tier-create-product-chosen", self.framed),
                        )
                    })
                } else {
                    None
                }
            } else {
                None
            };
            let hits = if selected.is_none() && !search.is_empty() {
                let found = self
                    .records
                    .search(db, scope, &["product"], &search)
                    .await?;
                self.records.picker_hits(&found)
            } else {
                Vec::new()
            };
            self.picker_html = render(&RecordPicker::new(
                "tier-create-product",
                "form",
                "product_id",
                "Product",
                &search,
                &hits,
                selected.as_ref().map(|(v, p)| (v.as_str(), p.clone())),
                ("pick_tier_product", "clear_tier_product"),
                self.errors.get("product_id").cloned().unwrap_or_default(),
            ))?;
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
                self.editing_tier = None;
                self.adding_member = false;
                self.errors.clear();
                self.form.clear();
                if self.tab == "tiers" {
                    self.form.insert("target_kind".into(), "customer".into());
                    self.form.insert("customer_kind".into(), "company".into());
                }
            }
            "close" => {
                self.creating = false;
                self.editing_tier = None;
                self.adding_member = false;
                self.errors.clear();
                self.member_errors.clear();
            }
            "open_add_member" => {
                if self.manage && self.selected_group_id.is_some() {
                    self.creating = false;
                    self.editing_tier = None;
                    self.adding_member = true;
                    self.member_errors.clear();
                    self.member_form.clear();
                    self.member_form
                        .insert("customer_kind".into(), "company".into());
                }
            }
            "close_member" => {
                self.adding_member = false;
                self.member_errors.clear();
            }
            "draft" => {
                let keep_product = self.form.get("product_id").cloned();
                self.form = posted(v);
                if let Some(pid) = keep_product {
                    self.form.entry("product_id".into()).or_insert(pid);
                }
                self.errors.clear();
            }
            "pick_tier_product" => {
                let Some(id) = text(v, "record").strip_prefix("product:") else {
                    return Err(Error::Invalid);
                };
                let c = db.get().await?;
                self.records
                    .check(&**c, scope, "product", id)
                    .await?
                    .map_err(|_| Error::Forbidden)?;
                self.form
                    .insert("product_id".into(), format!("product:{id}"));
            }
            "clear_tier_product" => {
                self.form.remove("product_id");
                self.form.remove("product_id_search");
            }
            "edit_tier" => {
                let id = text(v, "value")
                    .parse::<i64>()
                    .map_err(|_| Error::Invalid)?;
                if let Some(co) = self.selected_company {
                    let c = db.get().await?;
                    if let Some(tier) =
                        catalog::get_price_tier(&**c, scope.tenant(), co, id).await?
                    {
                        self.creating = false;
                        self.editing_tier = Some((tier.id, tier.revision));
                        self.adding_member = false;
                        self.errors.clear();
                        self.form.clear();
                        self.form
                            .insert("min_quantity".into(), tier.min_quantity.unwrap_or_default());
                        self.form.insert("unit_price".into(), tier.unit_price);
                        self.form
                            .insert("valid_from".into(), tier.valid_from.unwrap_or_default());
                        self.form
                            .insert("valid_to".into(), tier.valid_to.unwrap_or_default());
                    }
                }
            }
            "create_price_tier" => {
                let keep_product = self.form.get("product_id").cloned();
                self.form = posted(v);
                if let Some(pid) = keep_product {
                    self.form.entry("product_id".into()).or_insert(pid);
                }
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let target_kind = self
                    .form
                    .get("target_kind")
                    .cloned()
                    .unwrap_or_else(|| "customer".into());
                let product_id = self
                    .form
                    .get("product_id")
                    .and_then(|s| s.strip_prefix("product:").unwrap_or(s).parse::<i64>().ok())
                    .unwrap_or(0);
                let mut input = json!({
                    "company_id": co,
                    "target_kind": target_kind,
                    "product_id": product_id,
                    "currency_code": self.form.get("currency_code").cloned().unwrap_or_default(),
                    "unit_price": self.form.get("unit_price").cloned().unwrap_or_default(),
                });
                if target_kind == "customer" {
                    input["customer_kind"] =
                        json!(self.form.get("customer_kind").cloned().unwrap_or_default());
                    input["customer_code"] =
                        json!(self.form.get("customer_code").cloned().unwrap_or_default());
                } else {
                    let gid = self
                        .form
                        .get("group_id")
                        .and_then(|s| s.parse::<i64>().ok())
                        .unwrap_or(0);
                    input["group_id"] = json!(gid);
                }
                for opt in ["min_quantity", "valid_from", "valid_to"] {
                    if let Some(val) = self
                        .form
                        .get(opt)
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                    {
                        input[opt] = json!(val);
                    }
                }
                self.submit_form(
                    db,
                    scope,
                    credential,
                    "create_price_tier",
                    "commerce.sales.price_tier.create",
                    input,
                )
                .await?;
            }
            "update_price_tier" => {
                self.form = posted(v);
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let Some((id, rev)) = self.editing_tier else {
                    return Ok(());
                };
                let opt = |key: &str| -> Value {
                    self.form
                        .get(key)
                        .map(|s| s.trim())
                        .filter(|s| !s.is_empty())
                        .map(|s| json!(s))
                        .unwrap_or(Value::Null)
                };
                let input = json!({
                    "company_id": co,
                    "id": id,
                    "revision": rev,
                    "min_quantity": opt("min_quantity"),
                    "unit_price": self.form.get("unit_price").cloned().unwrap_or_default(),
                    "valid_from": opt("valid_from"),
                    "valid_to": opt("valid_to"),
                });
                self.submit_form(
                    db,
                    scope,
                    credential,
                    "update_price_tier",
                    "commerce.sales.price_tier.update",
                    input,
                )
                .await?;
            }
            "toggle_price_tier" => {
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let id = text(v, "value")
                    .parse::<i64>()
                    .map_err(|_| Error::Invalid)?;
                let c = db.get().await?;
                let Some(tier) = catalog::get_price_tier(&**c, scope.tenant(), co, id).await?
                else {
                    return Ok(());
                };
                let input = json!({
                    "company_id": co,
                    "id": tier.id,
                    "revision": tier.revision,
                    "active": !tier.active,
                });
                self.submit_simple(
                    db,
                    scope,
                    credential,
                    "toggle_price_tier",
                    "commerce.sales.price_tier.set_active",
                    input,
                )
                .await?;
            }
            "create_customer_group" => {
                self.form = posted(v);
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let input = json!({
                    "company_id": co,
                    "code": self.form.get("code").cloned().unwrap_or_default(),
                    "name": self.form.get("name").cloned().unwrap_or_default(),
                });
                self.submit_form(
                    db,
                    scope,
                    credential,
                    "create_customer_group",
                    "commerce.sales.customer_group.create",
                    input,
                )
                .await?;
            }
            "save_group_field" => {
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let id = text(v, "id").parse::<i64>().map_err(|_| Error::Invalid)?;
                let submitted = v["value"].as_str().ok_or(Error::Invalid)?;
                let rev = v["version"]
                    .as_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .ok_or(Error::Invalid)?;
                let call = Call {
                    scope,
                    credential,
                    service: PAGES,
                    event: "save_group_field",
                    contract: "commerce.sales.customer_group.update",
                };
                let status = match self
                    .contracts
                    .submit(
                        db,
                        &call,
                        json!({"company_id": co, "id": id, "revision": rev, "name": submitted}),
                    )
                    .await
                {
                    Ok(_) => CommitStatus::Saved,
                    Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                        let reasons: Vec<&str> =
                            fields.values().flatten().map(String::as_str).collect();
                        CommitStatus::refusal("Name", submitted, &reasons)
                    }
                    Err(e) => CommitStatus::Error(contract_error_message(&e)),
                };
                self.statuses.put(format!("group-{id}"), status);
            }
            "toggle_customer_group" => {
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let id = text(v, "value")
                    .parse::<i64>()
                    .map_err(|_| Error::Invalid)?;
                let c = db.get().await?;
                let Some(group) = catalog::get_customer_group(&**c, scope.tenant(), co, id).await?
                else {
                    return Ok(());
                };
                let input = json!({
                    "company_id": co,
                    "id": group.id,
                    "revision": group.revision,
                    "active": !group.active,
                });
                self.submit_simple(
                    db,
                    scope,
                    credential,
                    "toggle_customer_group",
                    "commerce.sales.customer_group.update",
                    input,
                )
                .await?;
            }
            "select_group" => {
                let id = text(v, "value")
                    .parse::<i64>()
                    .map_err(|_| Error::Invalid)?;
                self.selected_group_id = Some(id);
                self.creating = false;
                self.editing_tier = None;
                self.adding_member = false;
                self.member_errors.clear();
                self.member_form.clear();
                self.member_form
                    .insert("customer_kind".into(), "company".into());
            }
            "assign_group_member" => {
                let form = params::form_values_checked(v, "member", params::FIELD_LIMIT)
                    .map_err(Error::refused)?;
                self.member_form = form.clone();
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let Some(gid) = self.selected_group_id else {
                    return Ok(());
                };
                let input = json!({
                    "company_id": co,
                    "group_id": gid,
                    "customer_kind": form.get("customer_kind").cloned().unwrap_or_default(),
                    "customer_code": form.get("customer_code").cloned().unwrap_or_default(),
                });
                let call = Call {
                    scope,
                    credential,
                    service: PAGES,
                    event: "assign_group_member",
                    contract: "commerce.sales.customer_group.assign",
                };
                match self.contracts.submit(db, &call, input).await {
                    Ok(_) => {
                        self.flash = Some((StatusKind::Success, "Saved.".into()));
                        self.adding_member = false;
                        self.member_errors.clear();
                        self.member_form.clear();
                    }
                    Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                        self.member_errors = fields;
                        self.flash = Some((
                            StatusKind::Error,
                            "The customer was not added. Check the fields below.".into(),
                        ));
                    }
                    Err(e) => {
                        self.flash = Some((
                            StatusKind::Error,
                            format!("The customer was not added. {}", contract_error_message(&e)),
                        ));
                    }
                }
            }
            "remove_group_member" => {
                let Some(co) = self.selected_company else {
                    return Ok(());
                };
                let Some(gid) = self.selected_group_id else {
                    return Ok(());
                };
                let val = text(v, "value");
                let (ck, cid_str) = val.split_once(':').ok_or(Error::Invalid)?;
                let cid = cid_str.parse::<i64>().map_err(|_| Error::Invalid)?;
                let input = json!({
                    "company_id": co,
                    "group_id": gid,
                    "customer_kind": ck,
                    "customer_id": cid,
                });
                self.submit_simple(
                    db,
                    scope,
                    credential,
                    "remove_group_member",
                    "commerce.sales.customer_group.remove_member",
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
                self.editing_tier = None;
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

    async fn submit_simple(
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

    pub(super) fn view(&self) -> Result<Html> {
        super::pricing_view::render_view(self)
    }
}

impl LiveState<Scope, Error> for PricingState {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match &r.input {
                LiveInput::Params(q) => {
                    self.company_touched = q.contains_key("company");
                    self.list =
                        ListState::parse(q, PRICING_SPEC.clone()).map_err(|_| Error::Invalid)?;
                    self.tab = match q.get("tab").map(String::as_str) {
                        Some("groups") => "groups".into(),
                        _ => "tiers".into(),
                    };
                    self.creating = false;
                    self.editing_tier = None;
                    self.adding_member = false;
                }
                LiveInput::Event(v) => self.event(r.db, r.scope, r.credential, v).await?,
                _ => {}
            }
            self.load(r.db, r.scope).await?;
            Ok(LiveBody {
                html: self.view()?.to_string(),
                query: {
                    let mut q = self.list.to_params();
                    q.insert("tab".into(), self.tab.clone());
                    q
                },
                ..LiveBody::default()
            })
        })
    }
}
