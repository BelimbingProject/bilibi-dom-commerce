use crate::{contributions::PAGES, prepare::text, Record, Sales, CONFIRM, MANAGE, VIEW};
use askama::Template;
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::{DisplayContext, DisplayPolicy, Format, Precision};
use bilibi_grid::{PageColumns, PageViews};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{
        LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState, MountFuture, Page, PageBody,
        PageFuture, PageRequest,
    },
    *,
};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, LazyLock},
};
mod drops;

pub(crate) struct Pages {
    sales: Arc<Sales>,
    currencies: Arc<bilibi_currency::Currencies>,
    products: Arc<bilibi_product::Products>,
    records: Arc<bilibi_records::Records>,
    parties: Arc<bilibi_tenancy::PartyProofs>,
    contracts: Arc<PageContracts>,
    views: Arc<PageViews>,
    display: Arc<DisplayPolicy>,
    locales: Arc<bilibi_locale::Locales>,
}
impl Pages {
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
    ) -> Self {
        Self {
            sales,
            currencies,
            products,
            records,
            parties,
            contracts,
            views,
            display,
            locales,
        }
    }
}
fn title(k: &str) -> &'static str {
    match k {
        "quotation" => "Quotations",
        "delivery" => "Delivery orders",
        _ => "Sales orders",
    }
}
fn path(k: &str) -> &'static str {
    match k {
        "quotation" => "/commerce/quotations",
        "delivery" => "/commerce/delivery-orders",
        _ => "/commerce/sales-orders",
    }
}
fn kind(op: &str) -> &'static str {
    match op {
        "quotation" | "quotations" => "quotation",
        "delivery" | "deliveries" => "delivery",
        _ => "order",
    }
}
fn render(t: &impl Template) -> Result<Html> {
    Html::render(t).map_err(|_| Error::Internal)
}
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
                        "confirmed",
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
impl Page<Scope, Error> for Pages {
    fn title(&self, op: &str) -> Option<&'static str> {
        Some(title(kind(op)))
    }
    fn render<'a>(&'a self, r: PageRequest<'a, Scope>) -> PageFuture<'a, Error> {
        Box::pin(async move {
            let mut state = State::new(self, r.operation, r.path, r.query, r.framed)?;
            state
                .load(r.db, r.scope.ok_or(Error::Unauthorized)?)
                .await?;
            Ok(PageBody {
                html: state.view()?.to_string(),
                live: true,
                title: Some(state.heading()),
            })
        })
    }
    fn mount<'a>(&'a self, r: PageRequest<'a, Scope>) -> MountFuture<'a, Scope, Error> {
        Box::pin(async move {
            Ok(Some(
                Box::new(State::new(self, r.operation, r.path, r.query, r.framed)?)
                    as Box<dyn LiveState<Scope, Error>>,
            ))
        })
    }
}
struct State {
    sales: Arc<Sales>,
    currencies: Arc<bilibi_currency::Currencies>,
    products: Arc<bilibi_product::Products>,
    records: Arc<bilibi_records::Records>,
    parties: Arc<bilibi_tenancy::PartyProofs>,
    /// A `?drop=` company to open the new-document review on, once.
    dropped: Option<String>,
    contracts: Arc<PageContracts>,
    currency_choices: Vec<Choice>,
    pickers: Vec<Html>,
    kind: &'static str,
    id: Option<i64>,
    framed: bool,
    list: ListState,
    columns: PageColumns,
    display_policy: Arc<DisplayPolicy>,
    locales: Arc<bilibi_locale::Locales>,
    display: DisplayContext,
    column_params: HashMap<String, String>,
    columns_open: bool,
    rows: Vec<Record>,
    record: Option<Record>,
    source: Option<Record>,
    source_requested: bool,
    history: Vec<Value>,
    manage: bool,
    confirm: bool,
    editing: bool,
    form: HashMap<String, String>,
    line_count: usize,
    flash: Option<(StatusKind, String)>,
    errors: BTreeMap<String, Vec<String>>,
    pending: Option<(String, String, Value)>,
    redirect: Option<String>,
    total: u64,
    /// Companies the actor's role may read. Never includes company 0.
    companies: Vec<crate::companies::Company>,
    /// The request named `company`, including an explicit empty value.
    company_touched: bool,
}
impl State {
    fn new(
        p: &Pages,
        op: &str,
        params: &HashMap<String, String>,
        q: &HashMap<String, String>,
        framed: bool,
    ) -> Result<Self> {
        let k = kind(op);
        let id = params::positive_id(params.get("id").map(String::as_str));
        let cols = if k == "delivery" {
            vec![
                ("company", "Company"),
                ("code", "Number"),
                ("customer", "Customer"),
                ("order", "Sales order"),
                ("status", "Status"),
            ]
        } else {
            vec![
                ("company", "Company"),
                ("code", "Number"),
                ("customer", "Customer"),
                ("total", "Total"),
                ("status", "Status"),
            ]
        };
        Ok(Self {
            sales: p.sales.clone(),
            currencies: p.currencies.clone(),
            products: p.products.clone(),
            records: p.records.clone(),
            parties: p.parties.clone(),
            dropped: q
                .get(bilibi_records::DROP_PARAM)
                .filter(|_| id.is_none() && k != "delivery")
                .cloned(),
            pickers: Vec::new(),
            currency_choices: Vec::new(),
            contracts: p.contracts.clone(),
            kind: k,
            id,
            framed,
            list: list(q)?,
            companies: Vec::new(),
            company_touched: q.contains_key("company"),
            columns: PageColumns::mount(
                p.views.clone(),
                &format!("commerce-{k}"),
                cols.into_iter()
                    .map(|(k, l)| BuiltinColumn::new(k, l))
                    .collect(),
            )
            .and_then(|columns| columns.with_record_slots(document_fields::ALL))
            .map_err(|_| Error::Internal)?,
            display_policy: p.display.clone(),
            locales: p.locales.clone(),
            display: DisplayContext::anonymous(),
            column_params: q.clone(),
            columns_open: false,
            rows: vec![],
            record: None,
            source: None,
            source_requested: k == "delivery" && q.contains_key("order_number"),
            history: vec![],
            manage: false,
            confirm: false,
            editing: k == "delivery" && q.contains_key("order_number"),
            form: q
                .get("order_number")
                .map(|n| HashMap::from([("order_number".into(), n.clone())]))
                .unwrap_or_default(),
            line_count: 1,
            flash: None,
            errors: BTreeMap::new(),
            pending: None,
            redirect: None,
            total: 0,
        })
    }
    fn heading(&self) -> String {
        self.record.as_ref().map_or_else(
            || title(self.kind).into(),
            |r| {
                format!(
                    "{} {}",
                    match self.kind {
                        "quotation" => "Quotation",
                        "delivery" => "Delivery order",
                        _ => "Sales order",
                    },
                    r.code
                )
            },
        )
    }
    /// Companies the list query should read. Empty means the role allows none.
    fn listed_companies(&self) -> Vec<i64> {
        let selected = self
            .list
            .filters
            .get("company")
            .and_then(|value| value.parse::<i64>().ok())
            .filter(|id| *id > 0 && self.companies.iter().any(|company| company.id == *id));
        match selected {
            Some(id) => vec![id],
            None => self
                .companies
                .iter()
                .map(|company| company.id)
                .filter(|id| *id > 0)
                .collect(),
        }
    }
    /// The company a new document is written for: the form, then the filter.
    fn writing_company(&self, scope: &Scope) -> Option<i64> {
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
    async fn load(&mut self, db: &mut Db, s: &Scope) -> Result<()> {
        let c = db.get().await?;
        self.companies = crate::companies::allowed(&**c, s, VIEW).await?;
        let allowed: Vec<i64> = self.companies.iter().map(|company| company.id).collect();
        let locale = self.locales.resolve(&**c, s, None).await?.locale;
        self.display = self.display_policy.display(&**c, s, None, locale).await?;
        self.currency_choices = self.currencies.choices(&**c, s).await?;
        if !self.columns_open {
            self.columns.from_params(db, s, &self.column_params).await?;
            self.columns_open = true;
        }
        self.columns.refresh_views(db, s).await?;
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
            self.list.filters.insert(
                "company".into(),
                selected.map(|id| id.to_string()).unwrap_or_default(),
            );
            self.company_touched = true;
            selected.filter(|id| *id > 0)
        };
        let grant_company = company.filter(|id| *id > 0);
        self.manage = match grant_company {
            Some(id) => crate::companies::holds(&**c, s, id, MANAGE).await.is_ok(),
            None => false,
        };
        self.confirm = match grant_company {
            Some(id) => crate::companies::holds(&**c, s, id, CONFIRM).await.is_ok(),
            None => false,
        };
        if let Some(id) = self.id {
            let company = company.ok_or(Error::NotFound)?;
            self.record = Some(self.sales.get(db, s, company, self.kind, id).await?);
            self.history = self.sales.history(db, s, company, id).await?;
        } else {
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
        if self.kind == "delivery" && self.editing && self.source_requested && self.source.is_none()
        {
            self.source_requested = false;
            if let Some(number) = self
                .form
                .get("order_number")
                .and_then(|v| v.parse::<i64>().ok())
            {
                if let Some(company) = self.writing_company(s) {
                    let c = db.get().await?;
                    let row=c.query_opt("SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order' AND number=$3 AND status='confirmed'", &[&s.tenant(),&company,&number]).await?;
                    if let Some(row) = row {
                        let record = self.sales.get(db, s, company, "order", row.get(0)).await?;
                        let lines = record.facts["lines"].as_array().ok_or(Error::Internal)?;
                        self.line_count = lines.len();
                        for (i, line) in lines.iter().enumerate() {
                            self.form.insert(
                                format!("line_{i}_quantity"),
                                text(line, "available").to_owned(),
                            );
                        }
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
        self.product_pickers(db, s).await?;
        Ok(())
    }
    /// The empty new-document review, as "+ Quotation" opens it.
    fn open_new(&mut self) {
        self.editing = true;
        self.form.clear();
        self.form.insert(
            "price_on".into(),
            jiff::Timestamp::now()
                .to_zoned(jiff::tz::TimeZone::UTC)
                .date()
                .to_string(),
        );
        self.errors.clear();
        self.line_count = 1;
        self.source = None;
        self.source_requested = false;
    }
    async fn product_pickers(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        self.pickers.clear();
        if !self.editing || self.kind == "delivery" {
            return Ok(());
        }
        let Some(company) = self.writing_company(scope) else {
            return Ok(());
        };
        for i in 0..self.line_count {
            let key = format!("line_{i}_product");
            let query = self
                .form
                .get(&format!("{key}_search"))
                .cloned()
                .unwrap_or_default();
            let chosen = self.form.get(&key).cloned();
            let mut selected = None;
            if let Some(value) = chosen.as_deref() {
                if let Some(id) = value
                    .strip_prefix("product:")
                    .and_then(|id| id.parse::<i64>().ok())
                    .filter(|id| *id > 0)
                {
                    let resolved = self
                        .records
                        .resolve(
                            db,
                            scope,
                            &[bilibi_records::Reference::new("product", id.to_string())],
                        )
                        .await?;
                    if let Some(record) = resolved.first() {
                        selected = Some((
                            value,
                            record.pill(format!("product-{i}-chosen"), self.framed),
                        ));
                    }
                    let c = db.get().await?;
                    let product = self.products.get(&**c, scope, id).await?;
                    let on = self
                        .form
                        .get("price_on")
                        .and_then(|s| s.parse::<bilibi_product::Date>().ok());
                    let currency = self.form.get("currency_code").cloned().unwrap_or_default();
                    let price = if let Some(on) = on.filter(|_| !currency.is_empty()) {
                        self.products
                            .price(&**c, scope, id, company, &currency, on)
                            .await?
                    } else {
                        None
                    };
                    self.form
                        .insert(format!("line_{i}_description"), product.name);
                    self.form
                        .insert(format!("line_{i}_unit"), product.base_unit);
                    self.form.insert(
                        format!("line_{i}_unit_price"),
                        price.map(|p| p.amount.to_string()).unwrap_or_default(),
                    );
                    if self.form[&format!("line_{i}_unit_price")].is_empty() {
                        self.errors.insert(format!("line_{i}_unit_price"), vec!["Price missing. Choose a currency and pricing date, then add a selling price in Products.".into()]);
                    } else {
                        self.errors.remove(&format!("line_{i}_unit_price"));
                    }
                }
            }
            let hits = if selected.is_none() && !query.is_empty() {
                self.records.search(db, scope, &["product"], &query).await?
            } else {
                vec![]
            };
            self.pickers.push(render(&RecordPicker::new(
                &format!("product-{i}"),
                "form",
                &key,
                "Product (optional)",
                &query,
                &self.records.picker_hits(&hits),
                selected,
                (&format!("pick_product_{i}"), &format!("clear_product_{i}")),
                vec![],
            ))?);
        }
        Ok(())
    }
    fn field(&self, key: &str, label: &str) -> Field {
        Field::in_form("form", key)
            .label(label)
            .value(self.form.get(key).cloned().unwrap_or_default())
            .errors(self.errors.get(key).cloned().unwrap_or_default())
    }
    fn company_field(&self) -> Field {
        self.field("company_id", "Company")
            .kind(InputKind::Select)
            .options(
                self.companies
                    .iter()
                    .filter(|company| company.id > 0)
                    .map(|company| Choice::new(&company.name, company.id.to_string()))
                    .collect(),
            )
    }
    fn fields(&self) -> Vec<Field> {
        if self.kind == "delivery" {
            return vec![
                self.company_field(),
                self.field("order_number", "Sales order number")
                    .required()
                    .hint("Load the lines to choose full or partial quantities."),
                self.field("reference", "Reference"),
                self.field("ship_to", "Ship-to address")
                    .kind(InputKind::Textarea)
                    .hint("This address is printed on the delivery order."),
            ];
        }
        let mut customer_kind = self
            .field("customer_kind", "Customer type")
            .kind(InputKind::Select)
            .options(vec![
                Choice::new("Company", "company"),
                Choice::new("Person", "person"),
            ]);
        let mut customer_code = self
            .field("customer_code", "Customer code")
            .hint("Use the code from Core Companies or Contacts.");
        // An order may take its customer from an accepted quotation. A quotation always names one.
        if self.kind == "quotation" {
            customer_kind = customer_kind.required();
            customer_code = customer_code.required();
        }
        let mut fields = vec![
            self.company_field(),
            self.field("price_on", "Pricing date")
                .kind(InputKind::Date)
                .hint("Use selling prices effective on this date."),
            customer_kind,
            customer_code,
            self.field("reference", "Reference"),
        ];
        if self.kind == "quotation" {
            fields.push(
                self.field("valid_until", "Valid until")
                    .required()
                    .kind(InputKind::Date),
            );
        }
        if self.kind == "order" {
            fields.push(self.field("quotation_number","Accepted quotation number").hint("Leave blank to enter an order directly. A quotation supplies the customer and lines, so leave them empty below."));
        }
        fields
    }
    fn line_fields(&self) -> Vec<Vec<Field>> {
        if self.kind == "delivery" {
            let Some(lines) = self
                .source
                .as_ref()
                .and_then(|r| r.facts["lines"].as_array())
            else {
                return Vec::new();
            };
            return lines.iter().enumerate().map(|(i,line)| {
                let label=format!("{} ({})",text(line,"description"),text(line,"unit"));
                let hint=format!("Ordered: {}. Delivered: {}. Remaining: {}. Available: {}. Leave blank or enter 0 to skip this line.",text(line,"quantity"),text(line,"delivered"),text(line,"remaining"),text(line,"available"));
                vec![self.field(&format!("line_{i}_quantity"),&label).hint(hint)]
            }).collect();
        }
        (0..self.line_count)
            .map(|i| {
                let mut fields = Vec::new();
                for (k, l) in [
                    ("description", "Description"),
                    ("quantity", "Quantity"),
                    ("unit", "Unit"),
                    ("unit_price", "Unit price"),
                    ("tax_code", "Tax code"),
                    ("tax_rate", "Tax rate (%)"),
                ] {
                    let field = self.field(&format!("line_{i}_{k}"), l);
                    fields.push(
                        if self.form.contains_key(&format!("line_{i}_product"))
                            && ["description", "unit", "unit_price"].contains(&k)
                        {
                            field.readonly()
                        } else {
                            field
                        },
                    );
                }
                fields
            })
            .collect()
    }
    fn input(&self, s: &Scope) -> Value {
        let Some(company) = self.writing_company(s) else {
            return json!({});
        };
        let mut v = json!({ "company_id": company });
        for (k, val) in &self.form {
            if !k.starts_with("line_") && !val.is_empty() {
                v[k] = json!(val);
            }
        }
        if self.kind == "delivery" {
            v["order_number"] = json!(self
                .form
                .get("order_number")
                .and_then(|v| v.parse::<i64>().ok())
                .unwrap_or(0));
            let lines = (0..self.line_count)
                .filter_map(|i| {
                    let quantity = self.form.get(&format!("line_{i}_quantity"))?.trim();
                    if quantity.is_empty()
                        || quantity
                            .parse::<rust_decimal::Decimal>()
                            .is_ok_and(|q| q.is_zero())
                    {
                        return None;
                    }
                    Some(json!({"order_line_number":i+1,"quantity":quantity}))
                })
                .collect::<Vec<_>>();
            v["lines"] = json!(lines);
            return v;
        }
        if self.kind == "order" {
            if let Some(q) = self.form.get("quotation_number").filter(|s| !s.is_empty()) {
                v["quotation_number"] = json!(q.parse::<i64>().unwrap_or(0));
                v.as_object_mut().expect("object input").remove("price_on");
            }
        }
        {
            let lines = (0..self.line_count)
                .filter_map(|i| {
                    let mut line = json!({});
                    for k in [
                        "description",
                        "quantity",
                        "unit",
                        "unit_price",
                        "tax_code",
                        "tax_rate",
                    ] {
                        line[k] = json!(self
                            .form
                            .get(&format!("line_{i}_{k}"))
                            .cloned()
                            .unwrap_or_default());
                    }
                    if let Some(code) = self
                        .form
                        .get(&format!("line_{i}_product"))
                        .filter(|s| !s.is_empty())
                    {
                        line["product_id"] = json!(code
                            .strip_prefix("product:")
                            .and_then(|id| id.parse::<i64>().ok())
                            .unwrap_or(0));
                    }
                    if text(&line, "description").is_empty()
                        && line["product_id"].is_null()
                        && text(&line, "quantity").is_empty()
                    {
                        None
                    } else {
                        Some(line)
                    }
                })
                .collect::<Vec<_>>();
            if !lines.is_empty() || v["quotation_number"].is_null() {
                v["lines"] = json!(lines);
            }
        }
        v
    }
    async fn submit(
        &mut self,
        db: &mut bilibi_database::Db,
        s: &Scope,
        credential: &str,
        event: &str,
        key: &'static str,
        input: Value,
    ) -> Result<()> {
        let call = Call {
            scope: s,
            credential,
            service: PAGES,
            event,
            contract: key,
        };
        match self.contracts.submit(db, &call, input).await {
            Ok(out) => {
                self.flash = Some((StatusKind::Success, "Saved.".into()));
                self.editing = false;
                self.errors.clear();
                self.form.clear();
                if self.id.is_none() {
                    if let Some(id) = out["id"].as_i64().or_else(|| out["result"]["id"].as_i64()) {
                        self.redirect = Some(format!("{}/{id}", path(self.kind)));
                    }
                }
            }
            Err(bilibi_agent_api::Error::InvalidInput(fields)) => {
                self.errors = fields;
                self.flash = Some((
                    StatusKind::Error,
                    "The record was not saved. Check the fields below.".into(),
                ));
            }
            Err(e) => {
                self.flash = Some((StatusKind::Error, format!("The record was not saved. {e}")));
            }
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
        let event = text(v, "type");
        if event.starts_with("pick_product_") || event.starts_with("clear_product_") {
            let Some(company) = self.writing_company(scope) else {
                return Ok(());
            };
            let c = db.get().await?;
            crate::companies::holds(&**c, scope, company, MANAGE).await?;
            let index = event
                .rsplit('_')
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|i| *i < self.line_count)
                .ok_or(Error::Invalid)?;
            let key = format!("line_{index}_product");
            if event.starts_with("pick_") {
                let id = text(v, "record")
                    .strip_prefix("product:")
                    .ok_or(Error::Invalid)?;
                let c = db.get().await?;
                self.records
                    .check(&**c, scope, "product", id)
                    .await?
                    .map_err(|_| Error::Forbidden)?;
                self.form.insert(key, format!("product:{id}"));
            } else {
                self.form.remove(&key);
                self.form.remove(&format!("{key}_search"));
                for fact in ["description", "unit", "unit_price"] {
                    self.form.remove(&format!("line_{index}_{fact}"));
                }
                self.errors.remove(&format!("line_{index}_unit_price"));
            }
            return Ok(());
        }
        match event {
            "filters" => {
                self.company_touched = true;
                self.list.apply_filters(
                    &params::form_values_checked(v, "filters", params::FIELD_LIMIT)
                        .map_err(bilibi_database::Error::refused)?,
                );
            }
            "page" => self.list.put_page(Some(text(v, "page"))),
            "grid" => {
                let query = self.list.to_params();
                self.columns
                    .handle(
                        db,
                        scope,
                        &PageColumns::event_values(v)?,
                        bilibi_grid::ViewCaller {
                            contracts: &self.contracts,
                            credential,
                            service: crate::contributions::PAGES,
                            event: "grid",
                            query,
                        },
                    )
                    .await?;
            }
            "clear-flash" => self.flash = None,
            "new" => self.open_new(),
            bilibi_records::DROP_EVENT => self.receive_drop(db, scope, text(v, "records")).await?,
            "close" => {
                self.editing = false;
                self.pending = None;
            }
            "draft" => {
                self.form = posted(v);
                self.errors.clear();
            }
            "add_line" => {
                if self.line_count < 100 {
                    self.line_count += 1;
                }
            }
            "create_quotation" | "create_order" | "create_delivery" => {
                self.form = posted(v);
                if self.kind == "delivery" && text(v, "intent") == "load_order" {
                    self.source = None;
                    self.source_requested = true;
                    return Ok(());
                }
                if self.kind == "delivery"
                    && self.source.as_ref().is_none_or(|r| {
                        self.form.get("order_number").map(String::as_str) != Some(r.code.as_str())
                    })
                {
                    self.source = None;
                    self.flash = Some((
                        StatusKind::Error,
                        "Load the sales order lines before saving.".into(),
                    ));
                    return Ok(());
                }
                if text(v, "intent") == "add_line" {
                    if self.line_count < 100 {
                        self.line_count += 1;
                    }
                    return Ok(());
                }
                let key = match self.kind {
                    "quotation" => "commerce.sales.quotation.create",
                    "delivery" => "commerce.sales.delivery.create",
                    _ => "commerce.sales.order.create",
                };
                self.submit(db, scope, credential, event, key, self.input(scope))
                    .await?;
            }
            "quotation_transition" | "order_transition" | "delivery_transition" => {
                if let Some(record) = self.record.as_ref().filter(|record| record.company_id > 0) {
                    let status = text(v, "form[status]");
                    let reason = text(v, "form[reason]");
                    let input = json!({"company_id":record.company_id,"id":record.id,"revision":record.revision,"status":status,"reason":reason});
                    let key = if self.kind == "quotation" {
                        "commerce.sales.quotation.transition"
                    } else if self.kind == "delivery" {
                        "commerce.sales.delivery.transition"
                    } else {
                        "commerce.sales.order.transition"
                    };
                    let call = Call {
                        scope,
                        credential,
                        service: PAGES,
                        event,
                        contract: key,
                    };
                    match self.contracts.preview(db, &call, input.clone()).await {
                        Ok(review) if review["valid"] == true => {
                            self.pending = Some((event.into(), key.into(), input))
                        }
                        Ok(review) => {
                            self.flash = Some((StatusKind::Error, review_refusal(&review)))
                        }
                        Err(e) => self.flash = Some((StatusKind::Error, e.to_string())),
                    };
                }
            }
            "confirm_action" => {
                if let Some((_event, key, input)) = self.pending.take() {
                    let key = if key == "commerce.sales.quotation.transition" {
                        "commerce.sales.quotation.transition"
                    } else if key == "commerce.sales.delivery.transition" {
                        "commerce.sales.delivery.transition"
                    } else {
                        "commerce.sales.order.transition"
                    };
                    let call = Call {
                        scope,
                        credential,
                        service: PAGES,
                        event: "confirm_action",
                        contract: key,
                    };
                    match self.contracts.commit(db, &call, input).await {
                        Ok(_) => self.flash = Some((StatusKind::Success, "Status updated.".into())),
                        Err(e) => self.flash = Some((StatusKind::Error, e.to_string())),
                    };
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn view(&self) -> Result<Html> {
        let mut flash = NO_FLASH;
        if let Some((kind, msg)) = &self.flash {
            match kind {
                StatusKind::Success => flash.success = msg,
                _ => flash.error = msg,
            }
        }
        let mut body = Html::EMPTY;
        let mut detail = Html::EMPTY;
        let mut history = Html::EMPTY;
        if let Some(record) = &self.record {
            let mut facts = vec![
                Fact {
                    title: "Status",
                    id: "status",
                    value: Html::text(&record.status),
                },
                Fact {
                    title: "Code",
                    id: "code",
                    value: Html::text(&record.code),
                },
            ];
            let fields = if self.kind == "delivery" {
                vec![
                    ("customer_code", "Customer code"),
                    ("order_number", "Sales order number"),
                    ("reference", "Reference"),
                ]
            } else {
                vec![
                    ("customer_code", "Customer code"),
                    ("currency_code", "Currency"),
                    ("price_on", "Pricing date"),
                    ("reference", "Reference"),
                    ("valid_until", "Valid until"),
                    ("subtotal", "Subtotal"),
                    ("tax_total", "Tax"),
                    ("total", "Total"),
                ]
            };
            for (key, _) in fields {
                let label = document_fields::get(key).label;
                let value = Html::text(text(&record.facts, key));
                facts.push(Fact {
                    title: label,
                    id: key,
                    value,
                });
            }
            detail = render(&Facts {
                id: "record-facts",
                items: facts,
            })?;
            if let Some(lines) = record.facts["lines"].as_array() {
                let columns = if self.kind == "delivery" {
                    vec![
                        ("description", "Description"),
                        ("ordered_quantity", "Ordered"),
                        ("quantity", "Delivery quantity"),
                        ("unit", "Unit"),
                    ]
                } else if self.kind == "order" {
                    vec![
                        ("description", "Description"),
                        ("quantity", "Ordered"),
                        ("delivered", "Delivered"),
                        ("remaining", "Remaining"),
                        ("available", "Available"),
                        ("unit", "Unit"),
                        ("unit_price", "Unit price"),
                        ("total", "Total"),
                    ]
                } else {
                    vec![
                        ("description", "Description"),
                        ("quantity", "Quantity"),
                        ("unit", "Unit"),
                        ("unit_price", "Unit price"),
                        ("tax_code", "Tax code"),
                        ("tax_total", "Tax"),
                        ("total", "Total"),
                    ]
                };
                let mut table = FlexTable::new(
                    "document-lines",
                    columns
                        .iter()
                        .map(|(k, l)| FlexColumn::new(k, k, l))
                        .collect(),
                    lines
                        .iter()
                        .enumerate()
                        .map(|(i, l)| {
                            let mut row = FlexRow::new(i.to_string());
                            for (k, _) in &columns {
                                row = row.slot(k, Html::text(text(l, k)));
                            }
                            row
                        })
                        .collect(),
                );
                table.caption = "Lines";
                body = render(&table)?;
            }
            if !self.history.is_empty() {
                history = render(&History {
                    rows: self
                        .history
                        .iter()
                        .map(|h| {
                            let at = text(h, "at")
                                .parse::<jiff::Timestamp>()
                                .map(|at| {
                                    self.display
                                        .render(at, Format::DateTime, Precision::Second)
                                        .text
                                })
                                .unwrap_or_default();
                            HistoryRow {
                                at,
                                from: text(h, "from").into(),
                                to: text(h, "to").into(),
                                user: h["user_id"].to_string(),
                                impersonator: h["impersonator_id"]
                                    .as_i64()
                                    .map(|i| i.to_string())
                                    .unwrap_or_default(),
                                reason: text(h, "reason").into(),
                            }
                        })
                        .collect(),
                })?;
            }
        } else {
            let rows = self
                .rows
                .iter()
                .map(|r| {
                    let company_name = self
                        .companies
                        .iter()
                        .find(|company| company.id == r.company_id)
                        .map(|company| company.name.as_str())
                        .unwrap_or("");
                    let mut row = FlexRow::new(r.id.to_string())
                        .slot("company", Html::text(company_name))
                        .slot(
                            "code",
                            render(&RecordLink {
                                workspace: self.framed,
                                kind: crate::MODULE,
                                record_id: &r.id.to_string(),
                                href: &format!("{}/{}", path(self.kind), r.id),
                                class: "",
                                body: Html::text(&r.code),
                            })?,
                        );
                    for (key, value) in [
                        ("order", text(&r.facts, "order_number")),
                        ("currency_code", text(&r.facts, "currency_code")),
                        ("price_on", text(&r.facts, "price_on")),
                        ("reference", text(&r.facts, "reference")),
                        ("valid_until", text(&r.facts, "valid_until")),
                        ("subtotal", text(&r.facts, "subtotal")),
                        ("tax_total", text(&r.facts, "tax_total")),
                        ("customer", text(&r.facts, "customer_code")),
                        ("status", &r.status),
                    ] {
                        row = row.slot(key, Html::text(value));
                    }
                    row = row.slot(
                        "total",
                        Html::text(&format!(
                            "{} {}",
                            text(&r.facts, "total"),
                            text(&r.facts, "currency_code")
                        )),
                    );
                    Ok(row)
                })
                .collect::<Result<Vec<_>>>()?;
            let mut table = self.columns.flex_table("commerce-table", rows);
            table.event = "grid";

            table.caption = title(self.kind);
            table.framed = false;
            if self.rows.is_empty() {
                table.empty = Some(TableEmpty::State(EmptyState::missing(
                    "No records here",
                    "Create a record or change the filters.",
                )));
            }
            body = render(&table)?;
        }
        let mut controls = vec![ToolbarControl::search(
            "commerce-search",
            "search",
            "Search",
            &self.list.search,
            "Code or customer code",
        )];
        {
            let statuses: &[&str] = if self.kind == "quotation" {
                &["", "draft", "sent", "accepted", "rejected", "expired"]
            } else if self.kind == "delivery" {
                &["", "draft", "shipped", "delivered", "cancelled"]
            } else {
                &["", "draft", "confirmed", "cancelled"]
            };
            let mut company_choices = vec![Choice::new("All", "")];
            company_choices.extend(
                self.companies
                    .iter()
                    .filter(|company| company.id > 0)
                    .map(|company| Choice::new(&company.name, company.id.to_string())),
            );
            controls.push(ToolbarControl::select(
                "commerce-company",
                "company",
                "Company",
                self.list.filters.get("company").map_or("", String::as_str),
                company_choices,
            ));
            controls.push(ToolbarControl::select(
                "commerce-status",
                "status",
                "Status",
                self.list.filters.get("status").map_or("", String::as_str),
                statuses
                    .iter()
                    .map(|s| Choice::new(if s.is_empty() { "All" } else { *s }, *s))
                    .collect(),
            ));
        }
        let toolbar = render(&FilterToolbar::new("commerce-filters", controls))?;
        let pagination = render(&Pagination::new(
            "commerce-pages",
            PageCounts::new(self.list.page, self.list.page_size, self.total),
            &[25, 50, 100],
        ))?;
        let action_options = if self.kind == "quotation" {
            match self.record.as_ref().map(|r| r.status.as_str()) {
                Some("draft") => vec!["sent"],
                Some("sent") => vec!["accepted", "rejected", "expired"],
                _ => vec![],
            }
        } else if self.kind == "delivery" {
            match self.record.as_ref().map(|r| r.status.as_str()) {
                Some("draft") => vec!["shipped", "cancelled"],
                Some("shipped") => vec!["delivered", "cancelled"],
                _ => vec![],
            }
        } else {
            match self.record.as_ref().map(|r| r.status.as_str()) {
                Some("draft") => {
                    if self.confirm {
                        vec!["confirmed", "cancelled"]
                    } else {
                        vec!["cancelled"]
                    }
                }
                Some("confirmed") => vec!["cancelled"],
                _ => vec![],
            }
        };
        let action_fields = vec![
            Field::in_form("form", "status")
                .label("New status")
                .required()
                .kind(InputKind::Select)
                .options(action_options.iter().map(|s| Choice::new(*s, *s)).collect()),
            Field::in_form("form", "reason")
                .label("Reason")
                .hint("Required when rejecting a quotation or cancelling an order or delivery."),
        ];
        let confirmation = if let Some((_, _, input)) = &self.pending {
            render(&ConfirmDialog {
                id: "commerce-confirm",
                consequence: "Change this record?",
                detail: &format!(
                    "Set status to {}. {}",
                    text(input, "status"),
                    if text(input, "status") == "confirmed" {
                        "Finance can use this confirmed order to prepare an invoice."
                    } else {
                        "The change stays in the status history."
                    }
                ),
                confirm: "Confirm",
                working: "Saving…",
                confirm_event: "confirm_action",
                cancel_event: "close",
            })?
        } else {
            Html::EMPTY
        };
        render(&View {
            variant: if self.id.is_some() {
                PageVariant::Detail
            } else {
                PageVariant::List
            },
            create_title: match self.kind {
                "quotation" => "New quotation",
                "delivery" => "New delivery order",
                _ => "New sales order",
            },
            create_event: match self.kind {
                "quotation" => "create_quotation",
                "delivery" => "create_delivery",
                _ => "create_order",
            },
            status_event: if self.kind == "quotation" {
                "quotation_transition"
            } else if self.kind == "delivery" {
                "delivery_transition"
            } else {
                "order_transition"
            },
            heading: self.heading(),
            kind: self.kind,
            delivery_link: self
                .record
                .as_ref()
                .filter(|r| r.kind == "order" && r.status == "confirmed")
                .map(|r| format!("/commerce/delivery-orders?order_number={}", r.code))
                .unwrap_or_default(),
            source_loaded: self.source.is_some(),
            record_id: self.id.map(|id| id.to_string()).unwrap_or_default(),
            back: path(self.kind),
            is_detail: self.id.is_some(),
            manage: self.manage,
            editing: self.editing,
            flash,
            fields: self.fields(),
            currency: Combobox::new("form-currency_code", "form[currency_code]")
                .label("Currency")
                .options(self.currency_choices.clone())
                .value(self.form.get("currency_code").cloned().unwrap_or_default())
                .errors(
                    self.errors
                        .get("currency_code")
                        .cloned()
                        .unwrap_or_default(),
                ),
            lines: self.line_fields(),
            pickers: self.pickers.clone(),
            line_description: if self.kind == "delivery" {
                "Choose the quantity for this delivery."
            } else {
                "Choose a product or type a description. Enter quantity and tax for each line."
            },
            line_count: self.line_count,
            body,
            detail,
            history,
            toolbar,
            pagination,
            action_fields,
            actions: self.manage && !action_options.is_empty(),
            confirmation,
            errors: self.errors.values().flatten().cloned().collect(),
        })
        .map(|html| self.drop_zone(html))
    }
}
impl LiveState<Scope, Error> for State {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            match &r.input {
                LiveInput::Params(q) => {
                    self.company_touched = q.contains_key("company");
                    self.list = list(q)?;
                    self.column_params = (*q).clone();
                    self.columns_open = false;
                }
                LiveInput::Event(v) => self.event(r.db, r.scope, r.credential, v).await?,
                _ => {}
            }
            self.load(r.db, r.scope).await?;
            Ok(LiveBody {
                html: self.view()?.to_string(),
                query: {
                    let mut q = self.list.to_params();
                    q.extend(self.columns.params());
                    q
                },
                redirect: self.redirect.take(),
                rows: self.rows.len(),
                ..LiveBody::default()
            })
        })
    }
}
#[derive(Template)]
#[template(path = "sales.html")]
struct View<'a> {
    variant: PageVariant,
    create_title: &'a str,
    create_event: &'a str,
    status_event: &'a str,
    heading: String,
    kind: &'a str,
    record_id: String,
    delivery_link: String,
    source_loaded: bool,
    back: &'a str,
    is_detail: bool,
    manage: bool,
    editing: bool,
    flash: FlashMap<'a>,
    fields: Vec<Field>,
    currency: Combobox,
    lines: Vec<Vec<Field>>,
    pickers: Vec<Html>,
    line_count: usize,
    line_description: &'a str,
    body: Html,
    detail: Html,
    history: Html,
    toolbar: Html,
    pagination: Html,
    action_fields: Vec<Field>,
    actions: bool,
    confirmation: Html,
    errors: Vec<String>,
}
#[derive(Template)]
#[template(path = "history.html")]
struct History {
    rows: Vec<HistoryRow>,
}
struct HistoryRow {
    at: String,
    from: String,
    to: String,
    user: String,
    impersonator: String,
    reason: String,
}

fn posted(v: &Value) -> HashMap<String, String> {
    v.as_object()
        .into_iter()
        .flatten()
        .filter_map(|(k, v)| {
            let key = k.strip_prefix("form[")?.strip_suffix(']')?;
            let value = v.as_str()?;
            let value = if key == "ship_to" {
                value.to_owned()
            } else {
                value.chars().take(1024).collect()
            };
            Some((key.to_owned(), value))
        })
        .take(810)
        .collect()
}

bilibi_ui::record_fields! { "commerce/sales", mod document_fields {
 PRICE_ON:bilibi_ui::RecordField::new("price_on","Pricing date",bilibi_ui::RecordFieldType::Date),ORDER:bilibi_ui::RecordField::new("order_number","Sales order number",bilibi_ui::RecordFieldType::String),CODE:bilibi_ui::RecordField::new("code","Number",bilibi_ui::RecordFieldType::String),CUSTOMER:bilibi_ui::RecordField::new("customer_code","Customer code",bilibi_ui::RecordFieldType::String).slot("customer"),CURRENCY:bilibi_ui::RecordField::new("currency_code","Currency",bilibi_ui::RecordFieldType::String),REFERENCE:bilibi_ui::RecordField::new("reference","Reference",bilibi_ui::RecordFieldType::String),EXPIRY:bilibi_ui::RecordField::new("valid_until","Valid until",bilibi_ui::RecordFieldType::Date),NET:bilibi_ui::RecordField::new("subtotal","Subtotal",bilibi_ui::RecordFieldType::Decimal),TAX:bilibi_ui::RecordField::new("tax_total","Tax",bilibi_ui::RecordFieldType::Decimal),TOTAL:bilibi_ui::RecordField::new("total","Total",bilibi_ui::RecordFieldType::Decimal),STATUS:bilibi_ui::RecordField::new("status","Status",bilibi_ui::RecordFieldType::String)
}}

/// The session's current company. A missing desk is not company 0.
fn current_company(scope: &Scope) -> Option<i64> {
    scope
        .current_company()
        .map(|company| company.get())
        .filter(|id| *id > 0)
}

fn review_refusal(review: &Value) -> String {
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
        "This change is no longer available. Reload the record and try again.".into()
    } else {
        messages.join(" ")
    }
}
