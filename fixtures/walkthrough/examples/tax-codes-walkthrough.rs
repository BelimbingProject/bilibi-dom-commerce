//! Live PostgreSQL walkthrough for `commerce/sales` consuming `base/ports.tax_codes`
//! when a tax-code catalog provider is mounted (for example Finance).
//!
//! Run against a fresh disposable PostgreSQL 18 database:
//! `BILIBI_ENV=development DATABASE_URL=postgres://... cargo run -p bilibi-commerce-walkthrough --example tax-codes-walkthrough`
use bilibi_agent_api::{
    page::PageContracts,
    plans::{PlanAuthority, PlanIdentity, PlannedOperation, Plans},
    Error as AgentError, Registry,
};
use bilibi_authz::{
    grants::Grants,
    roles::{Query as RoleQuery, Sort as RoleSort},
};
use bilibi_commerce_sales::{Sales, SERVICE as SALES_SERVICE};
use bilibi_database::{page_write, Db, Error, Result};
use bilibi_database_pool::{pool_with, PoolLimits};
use bilibi_module_registry::{Contribution, Layer, Module, Provenance, Services};
use bilibi_ports::{
    on_client, PortClient, TaxCode, TaxCodeCatalog, TaxCodeFuture, TaxCodeProvider, TAX_CODES,
};
use bilibi_tenancy::{Authentication, ProofFuture, Scope};
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
use tokio_postgres::{GenericClient, Transaction};

bilibi_walkthrough_fixture::walkthrough_vocabulary!();
bilibi_walkthrough_fixture::walkthrough_module_roles!();

const TENANT: i64 = 1;
const COMPANY: i64 = 1;
const MANAGER: i64 = 1;
const OUTSIDER: i64 = 2;
const ADMIN: i64 = 4;
const OTHER_TENANT: i64 = 2;
const OTHER_TENANT_USER: i64 = 5;
const CORE_ADMIN: i64 = 6;
const PROVIDER_MODULE: &str = "walkthrough/tax_catalog";

static PROVIDER_CALLS: AtomicUsize = AtomicUsize::new(0);

struct WalkthroughTaxProvider;

async fn query_active_codes(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company_id: i64,
) -> Result<Vec<TaxCode>> {
    PROVIDER_CALLS.fetch_add(1, Ordering::SeqCst);
    let rows = client
        .query(
            "SELECT code, rate, name \
             FROM walkthrough_sales_tax_codes \
             WHERE tenant_id = $1 AND company_id = $2 AND active = true \
             ORDER BY code ASC",
            &[&scope.tenant(), &company_id],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|row| TaxCode {
            code: row.get(0),
            rate: row.get(1),
            name: row.get(2),
        })
        .collect())
}

impl TaxCodeProvider for WalkthroughTaxProvider {
    fn list<'a>(
        &'a self,
        client: PortClient<'a>,
        scope: &'a Scope,
        company_id: i64,
    ) -> TaxCodeFuture<'a> {
        Box::pin(
            async move { on_client!(client, |c| query_active_codes(c, scope, company_id).await) },
        )
    }
}

inventory::submit! {
    Module {
        id: PROVIDER_MODULE,
        layer: Layer::Domains,
        dependencies: &["base/ports"],
        migrations: &[],
        services: &[],
    }
}

inventory::submit! {
    Contribution::new(
        TAX_CODES,
        "walkthrough/tax_catalog.tax_codes",
        Provenance {
            module: PROVIDER_MODULE,
            source: file!(),
            line: line!(),
        },
        &TaxCodeCatalog {
            provider: &WalkthroughTaxProvider,
        },
    )
}

struct Held<'a>(&'a Scope);
impl PlanAuthority for Held<'_> {
    fn verify<'a>(&'a self, _: &'a Transaction<'_>) -> ProofFuture<'a, PlanIdentity> {
        Box::pin(async move {
            Ok(PlanIdentity {
                scope: self.0.clone(),
                credential_binding: "tax-codes-walkthrough".into(),
            })
        })
    }
}

fn check(ok: bool, msg: &str) -> Result<()> {
    if !ok {
        eprintln!("FAIL: {msg}");
        return Err(Error::Invalid);
    }
    println!("ok: {msg}");
    Ok(())
}

async fn write(
    db: &mut Db,
    plans: &Plans,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<Value> {
    plans
        .commit(
            db,
            scope,
            &Held(scope),
            &[PlannedOperation {
                key: key.into(),
                input,
            }],
        )
        .await
        .map(|result| result["results"][0]["result"]["result"].clone())
        .map_err(|error| {
            eprintln!("operation {key} failed: {error:?}");
            Error::Invalid
        })
}

async fn write_err(
    db: &mut Db,
    plans: &Plans,
    scope: &Scope,
    key: &str,
    input: Value,
) -> std::result::Result<Value, AgentError> {
    plans
        .commit(
            db,
            scope,
            &Held(scope),
            &[PlannedOperation {
                key: key.into(),
                input,
            }],
        )
        .await
}

fn extract_field_error(err: &AgentError, field: &str) -> Option<String> {
    match err {
        AgentError::InvalidInput(fields) => fields.get(field).and_then(|v| v.first()).cloned(),
        AgentError::PlanRejected(val) => val[0]["error"]["fields"][field][0]
            .as_str()
            .or_else(|| val["results"][0]["error"]["fields"][field][0].as_str())
            .map(ToOwned::to_owned),
        _ => None,
    }
}

async fn send_grid_lines(
    pages: &PageService<Scope, Error>,
    contracts: &PageContracts,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    operation: &'static str,
    record_id: i64,
    rows_json: &str,
) -> Result<String> {
    let path = HashMap::from([("id".into(), record_id.to_string())]);
    let query = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let _ = state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Params(&query),
        })
        .await?;
    let event = json!({
        "type": "save_grid_lines",
        "rows": rows_json,
    });
    let permit = contracts.permit("commerce/sales.pages", "save_grid_lines");
    let body = page_write::during(
        page_write::Event {
            service: "commerce/sales.pages",
            name: "save_grid_lines".into(),
            permit,
        },
        state.update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(&event),
        }),
    )
    .await?;
    Ok(body.html)
}

#[tokio::main]
async fn main() -> Result<()> {
    bilibi_base::link();
    bilibi_core::link();
    bilibi_domains::link();
    bilibi_extensions::link();

    let url = std::env::var("DATABASE_URL").map_err(|_| Error::Invalid)?;
    // Pool size 1 proves ADR 38: calling `ports.tax_codes` inside an open
    // `MutationTransaction` or preview transaction never deadlocks or takes a
    // second connection.
    let pool = pool_with(
        &url,
        PoolLimits {
            size: 1,
            wait: Duration::from_secs(5),
            independent: 1,
        },
    )?;
    let mut unit = pool.open();
    let db = &mut unit;
    let modules = bilibi_module_registry::discover()?;
    bilibi_database::migrate(db, &modules).await?;
    bilibi_walkthrough_fixture::install(db).await?;
    bilibi_walkthrough_fixture::set_instance_role(db, "development").await?;

    let mut services = Services::default();
    services.provide("bootstrap.independent", Arc::new(pool.independent()))?;
    services.provide("bootstrap.background", Arc::new(pool.background()))?;
    services.provide(
        bilibi_database::NOTIFICATIONS,
        Arc::new(pool.notifications()),
    )?;
    services.provide("bootstrap.composition", Arc::new(bilibi_web::composition()))?;
    services.install(&modules)?;
    bilibi_database::seeds::run(db, &modules, services.catalog()?, &services).await?;
    if std::env::var("BILIBI_ENV").as_deref() == Ok("development") {
        services
            .get::<bilibi_base::step_up::StepUp>(bilibi_base::step_up::SERVICE)?
            .set_enforced(false);
    }

    let grants = services.get::<Grants>("base/authz.grants")?;
    grants.reconcile(db).await?;
    let auth = services.get::<Authentication>("base/tenancy.authentication")?;
    let plans = services.get::<Plans>("base/agent_api.plans")?;
    let registry = services.get::<Registry>("base/agent_api.registry")?;
    let sales = services.get::<Sales>(SALES_SERVICE)?;
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;

    // Give admin desk & grant tenant_owner to manager.
    let admin = {
        let (raw_admin, operator) = {
            let client = db.get().await?;
            let raw_admin = auth
                .authenticate(&**client, TENANT, ADMIN, "tax-walkthrough".into())
                .await?;
            let operator = auth
                .authenticate(&**client, TENANT, CORE_ADMIN, "tax-walkthrough".into())
                .await?;
            (raw_admin, operator)
        };
        db.release();
        let person = if let Some(p) = raw_admin.actor().person() {
            p
        } else {
            let created = write(
                db,
                &plans,
                &operator,
                "core.person.create",
                json!({"name": "Tax Proof Admin", "kind": "human"}),
            )
            .await?;
            let pid = bilibi_person::PersonId::new(created["id"].as_i64().ok_or(Error::Invalid)?)
                .map_err(|_| Error::Invalid)?;
            users
                .link_person(db, &operator, ADMIN, pid)
                .await
                .map_err(|_| Error::Invalid)?;
            pid
        };
        if raw_admin.current_company().is_none() {
            users
                .set_desk(db, &operator, COMPANY, person.get(), true)
                .await?;
        }
        let client = db.get().await?;
        auth.authenticate(&**client, TENANT, ADMIN, "tax-walkthrough".into())
            .await?
    };
    db.release();

    let roles = {
        let client = db.get().await?;
        bilibi_authz::roles::list(
            &**client,
            &admin,
            &[],
            &RoleQuery {
                search: String::new(),
                sort: RoleSort::Name,
                descending: false,
                page: 1,
                page_size: 100,
            },
        )
        .await?
    };
    db.release();
    let owner_role = roles
        .entries
        .iter()
        .find(|r| r.code.as_deref() == Some("tenant_owner"))
        .ok_or(Error::NotFound)?
        .id;
    grants
        .assign_role(db, &admin, MANAGER, owner_role, true)
        .await?;

    let (manager, outsider, other_tenant) = {
        let client = db.get().await?;
        let manager = auth
            .authenticate(&**client, TENANT, MANAGER, "tax-walkthrough".into())
            .await?;
        let outsider = auth
            .authenticate(&**client, TENANT, OUTSIDER, "tax-walkthrough".into())
            .await?;
        let other_tenant = auth
            .authenticate(
                &**client,
                OTHER_TENANT,
                OTHER_TENANT_USER,
                "tax-walkthrough".into(),
            )
            .await?;
        (manager, outsider, other_tenant)
    };
    db.release();

    let customer_company_id: i64 = {
        let client = db.get().await?;
        let cid: i64 = client
            .query_one(
                "SELECT id FROM companies WHERE tenant_id=$1 AND code='company_002'",
                &[&TENANT],
            )
            .await?
            .get(0);
        client
            .execute(
                "INSERT INTO company_relationships (tenant_id, source_organisation_id, target_organisation_id, role_id) \
                 SELECT $1, $2, $3, id FROM company_relationship_roles WHERE tenant_id=$1 AND code='customer'",
                &[&TENANT, &COMPANY, &cid],
            )
            .await?;
        cid
    };
    db.release();

    // Seed walkthrough tax-code table.
    {
        let client = db.get_mut().await?;
        client
            .batch_execute(
                "CREATE TABLE IF NOT EXISTS walkthrough_sales_tax_codes (
                     id bigserial PRIMARY KEY,
                     tenant_id bigint NOT NULL,
                     company_id bigint NOT NULL,
                     code varchar(50) NOT NULL,
                     rate numeric(9, 4) NOT NULL,
                     name varchar(200) NOT NULL,
                     active boolean NOT NULL DEFAULT true
                 );
                 TRUNCATE walkthrough_sales_tax_codes RESTART IDENTITY;
                 INSERT INTO walkthrough_sales_tax_codes (tenant_id, company_id, code, rate, name, active)
                 VALUES
                     (1, 1, 'SST6',  6.0000, 'Sales Tax 6%',   true),
                     (1, 1, 'SST8',  8.0000, 'Service Tax 8%', true),
                     (1, 1, 'OLD6',  6.0000, 'Legacy Tax 6%',  true),
                     (1, 1, 'INACT', 5.0000, 'Inactive Tax',   false),
                     (1, 2, 'C2TAX', 10.0000, 'Other Co Tax',  true),
                     (2, 1, 'T2TAX', 12.0000, 'Other Tenant',  true);",
            )
            .await?;
    }
    db.release();

    // (a) Authorized user lists active tax codes via facade & MCP read op.
    check(
        sales.tax_codes_available(),
        "mounted provider reports sales.tax_codes_available() == true",
    )?;
    let listed = sales
        .tax_codes(db, &manager, COMPANY)
        .await?
        .expect("mounted catalog");
    let listed_codes: Vec<(&str, Decimal)> = listed
        .iter()
        .map(|tc| (tc.code.as_str(), tc.rate.normalize()))
        .collect();
    check(
        listed_codes
            == vec![
                ("OLD6", Decimal::from(6)),
                ("SST6", Decimal::from(6)),
                ("SST8", Decimal::from(8)),
            ],
        "facade lists active company 1 tax codes (inactive and cross-company/tenant excluded)",
    )?;
    let mcp_listed = &registry
        .read(
            db,
            &manager,
            "commerce.sales.tax_codes.list",
            &json!({"company_id": COMPANY}),
        )
        .await
        .map_err(|_| Error::Invalid)?["result"];
    check(
        mcp_listed["catalog_mounted"] == true
            && mcp_listed["items"].as_array().is_some_and(|items| {
                items.len() == 3
                    && items[1]["code"] == "SST6"
                    && items[1]["rate"] == "6"
                    && items[2]["code"] == "SST8"
                    && items[2]["rate"] == "8"
            }),
        "MCP commerce.sales.tax_codes.list returns catalog_mounted: true and active codes",
    )?;

    // (b) Unauthorized / cross-company / cross-tenant callers are refused BEFORE
    //     TaxCodeProvider::list is ever invoked (assert provider call count unchanged!).
    let calls_before = PROVIDER_CALLS.load(Ordering::SeqCst);
    let unauth_facade = sales.tax_codes(db, &outsider, COMPANY).await;
    check(
        matches!(unauth_facade, Err(Error::Forbidden)),
        "unauthorized facade tax_codes call is refused with Forbidden",
    )?;
    let unauth_mcp = registry
        .read(
            db,
            &outsider,
            "commerce.sales.tax_codes.list",
            &json!({"company_id": COMPANY}),
        )
        .await;
    check(
        unauth_mcp.is_err(),
        "unauthorized MCP commerce.sales.tax_codes.list is refused",
    )?;
    let cross_co_mcp = registry
        .read(
            db,
            &manager,
            "commerce.sales.tax_codes.list",
            &json!({"company_id": customer_company_id}),
        )
        .await;
    check(
        cross_co_mcp.is_err(),
        "cross-company commerce.sales.tax_codes.list is refused",
    )?;
    let cross_tenant_mcp = registry
        .read(
            db,
            &other_tenant,
            "commerce.sales.tax_codes.list",
            &json!({"company_id": COMPANY}),
        )
        .await;
    check(
        cross_tenant_mcp.is_err(),
        "cross-tenant commerce.sales.tax_codes.list is refused",
    )?;
    let unauth_write = write_err(
        db,
        &plans,
        &outsider,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "lines": [{
                "description": "Unauthorized line",
                "quantity": "1",
                "unit": "pcs",
                "unit_price": "10.00",
                "tax_code": "SST6"
            }]
        }),
    )
    .await;
    check(
        unauth_write.is_err(),
        "unauthorized quotation.create is refused",
    )?;
    let calls_after = PROVIDER_CALLS.load(Ordering::SeqCst);
    check(
        calls_before == calls_after,
        &format!(
            "TaxCodeProvider::list was NEVER invoked for unauthorized/cross-company/cross-tenant callers (calls before={calls_before}, after={calls_after})"
        ),
    )?;

    // (c) Creating quotation with lowercase `sst6` and omitted `tax_rate` auto-fills
    //     canonical `SST6` + `6`, and carries through quotation -> order -> delivery -> v1 events!
    let q_auto = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "reference": "TAX-AUTO-FILL",
            "lines": [{
                "description": "Precision Sensor",
                "quantity": "2",
                "unit": "pcs",
                "unit_price": "100.00",
                "tax_code": "sst6"
            }]
        }),
    )
    .await?;
    let q_auto_id = q_auto["id"].as_i64().ok_or(Error::Invalid)?;
    let q_auto_line = &q_auto["record"]["facts"]["lines"][0];
    check(
        q_auto_line["tax_code"] == "SST6"
            && q_auto_line["tax_rate"] == "6"
            && q_auto_line["tax_total"] == "12.00"
            && q_auto["record"]["facts"]["total"] == "212.00",
        "quotation.create with lowercase sst6 and omitted tax_rate auto-fills SST6 + 6% and computes 212.00 total",
    )?;

    // Flow: quotation draft -> sent -> accepted -> order -> confirmed -> delivery -> shipped -> delivered.
    write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.transition",
        json!({"company_id": COMPANY, "id": q_auto_id, "revision": 1, "status": "sent"}),
    )
    .await?;
    write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.transition",
        json!({"company_id": COMPANY, "id": q_auto_id, "revision": 2, "status": "accepted"}),
    )
    .await?;
    let other_pricing = write_err(
        db,
        &plans,
        &manager,
        "commerce.sales.order.create",
        json!({"company_id": COMPANY, "quotation_id": q_auto_id, "prices_include_tax": true}),
    )
    .await
    .expect_err("pricing that differs from the quotation must be refused");
    check(
        extract_field_error(&other_pricing, "prices_include_tax").is_some(),
        "order.create refuses prices_include_tax that differs from the quotation",
    )?;
    let line_pricing = write_err(
        db,
        &plans,
        &manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": [{"description": "Line pricing", "quantity": "1", "unit": "pcs", "unit_price": "10.00", "price_includes_tax": true}]
        }),
    )
    .await;
    check(
        line_pricing.is_err(),
        "a line cannot override the document's prices_include_tax",
    )?;
    let so = write(
        db,
        &plans,
        &manager,
        "commerce.sales.order.create",
        json!({"company_id": COMPANY, "quotation_id": q_auto_id, "prices_include_tax": false}),
    )
    .await?;
    let so_id = so["id"].as_i64().ok_or(Error::Invalid)?;
    write(
        db,
        &plans,
        &manager,
        "commerce.sales.order.transition",
        json!({"company_id": COMPANY, "id": so_id, "revision": 1, "status": "confirmed"}),
    )
    .await?;
    let dlv = write(
        db,
        &plans,
        &manager,
        "commerce.sales.delivery.create",
        json!({"company_id": COMPANY, "order_id": so_id}),
    )
    .await?;
    let dlv_id = dlv["id"].as_i64().ok_or(Error::Invalid)?;
    write(
        db,
        &plans,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": COMPANY, "id": dlv_id, "revision": 1, "status": "shipped"}),
    )
    .await?;
    write(
        db,
        &plans,
        &manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": COMPANY, "id": dlv_id, "revision": 2, "status": "delivered"}),
    )
    .await?;
    {
        let client = db.get().await?;
        let confirmed_payload: Value = client
            .query_one(
                "SELECT payload FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.order_confirmed' AND subject=$2 LIMIT 1",
                &[&TENANT, &format!("order:{so_id}")],
            )
            .await?
            .get(0);
        let delivered_payload: Value = client
            .query_one(
                "SELECT payload FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.delivery_delivered' AND subject=$2 LIMIT 1",
                &[&TENANT, &format!("delivery:{dlv_id}")],
            )
            .await?
            .get(0);
        check(
            confirmed_payload["lines"][0]["tax_code"] == "SST6"
                && confirmed_payload["lines"][0]["tax_rate"] == "6"
                && confirmed_payload["lines"][0]["tax_total"] == "12.00"
                && delivered_payload["order_id"] == so_id
                && delivered_payload["lines"][0]["order_line_number"] == 1,
            "quote -> order -> delivery v1 events carry exact canonical SST6 / 6% for Finance handoff",
        )?;
    }
    db.release();

    // (d) Unknown and inactive tax codes are refused with clear error listing active codes.
    let err_nope = write_err(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "lines": [{
                "description": "Bad tax line",
                "quantity": "1",
                "unit": "pcs",
                "unit_price": "10.00",
                "tax_code": "NOPE",
                "tax_rate": "6"
            }]
        }),
    )
    .await
    .expect_err("unknown code must be refused");
    let nope_msg = extract_field_error(&err_nope, "tax_code").unwrap_or_default();
    check(
        nope_msg.contains("NOPE") && nope_msg.contains("SST6") && nope_msg.contains("SST8"),
        &format!("unknown tax code NOPE refused with clear active-code message: {nope_msg}"),
    )?;

    let err_inactive = write_err(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "lines": [{
                "description": "Inactive tax line",
                "quantity": "1",
                "unit": "pcs",
                "unit_price": "10.00",
                "tax_code": "INACT",
                "tax_rate": "5"
            }]
        }),
    )
    .await
    .expect_err("inactive code must be refused");
    check(
        extract_field_error(&err_inactive, "tax_code").is_some_and(|msg| msg.contains("INACT")),
        "inactive tax code INACT is refused on tax_code",
    )?;

    // (e) Mismatched rates (`NONE` + `6%`, blank + `6%`, `SST6` + `8%`) are refused,
    //     while exact Decimal match (`SST6` + `"6.00"`) succeeds.
    for (label, code, rate, expected_field) in [
        ("NONE + 6%", json!("NONE"), "6", "tax_code"),
        ("blank + 6%", Value::Null, "6", "tax_code"),
        ("SST6 + 8%", json!("SST6"), "8", "tax_rate"),
    ] {
        let err = write_err(
            db,
            &plans,
            &manager,
            "commerce.sales.quotation.create",
            json!({
                "company_id": COMPANY,
                "customer_kind": "company",
                "customer_code": "company_002",
                "currency_code": "MYR",
                "valid_until": "2999-12-31",
                "lines": [{
                    "description": label,
                    "quantity": "1",
                    "unit": "pcs",
                    "unit_price": "10.00",
                    "tax_code": code,
                    "tax_rate": rate
                }]
            }),
        )
        .await
        .expect_err("mismatched rate must be refused");
        check(
            extract_field_error(&err, expected_field).is_some(),
            &format!("mismatched {label} is refused on {expected_field}"),
        )?;
    }

    let exact_dec = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "reference": "TAX-EXACT-DEC",
            "lines": [{
                "description": "Exact decimal match",
                "quantity": "1",
                "unit": "pcs",
                "unit_price": "50.00",
                "tax_code": "sst6",
                "tax_rate": "6.00"
            }]
        }),
    )
    .await?;
    check(
        exact_dec["record"]["facts"]["lines"][0]["tax_code"] == "SST6"
            && exact_dec["record"]["facts"]["lines"][0]["tax_total"] == "3.00",
        "exact Decimal match SST6 + 6.00 succeeds and normalizes code to SST6",
    )?;

    // (f) Zero-tax lines (`NONE` / blank with `0%` or omitted `tax_rate`) succeed
    //     even though `NONE` is not listed in the active provider catalog.
    let zero_tax = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "reference": "TAX-ZERO-LINES",
            "lines": [
                {"description": "Zero explicit NONE", "quantity": "1", "unit": "pcs", "unit_price": "10.00", "tax_code": "none", "tax_rate": "0"},
                {"description": "Zero omitted rate NONE", "quantity": "1", "unit": "pcs", "unit_price": "10.00", "tax_code": "NONE"},
                {"description": "Zero blank code", "quantity": "1", "unit": "pcs", "unit_price": "10.00", "tax_code": null, "tax_rate": "0"},
                {"description": "Zero both omitted", "quantity": "1", "unit": "pcs", "unit_price": "10.00"}
            ]
        }),
    )
    .await?;
    let zlines = zero_tax["record"]["facts"]["lines"]
        .as_array()
        .ok_or(Error::Invalid)?;
    check(
        zlines.len() == 4
            && zlines[0]["tax_code"] == "NONE"
            && zlines[0]["tax_rate"] == "0"
            && zlines[1]["tax_code"] == "NONE"
            && zlines[1]["tax_rate"] == "0"
            && zlines[2]["tax_code"].is_null()
            && zlines[2]["tax_rate"] == "0"
            && zlines[3]["tax_code"].is_null()
            && zlines[3]["tax_rate"] == "0",
        "zero-tax lines (NONE / blank, with 0% or omitted rate) succeed cleanly",
    )?;

    // (g) Legacy/deactivated code on an existing saved quotation stays readable,
    //     header-updatable, non-tax patchable, full-replace saveable, and duplicatable,
    //     while newly added or tax-changed lines validate strictly against active codes!
    let legacy_q = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "reference": "TAX-LEGACY-Q",
            "lines": [{
                "description": "Legacy Taxed Item",
                "quantity": "2",
                "unit": "pcs",
                "unit_price": "50.00",
                "tax_code": "OLD6"
            }]
        }),
    )
    .await?;
    let legacy_id = legacy_q["id"].as_i64().ok_or(Error::Invalid)?;
    check(
        legacy_q["record"]["facts"]["lines"][0]["tax_code"] == "OLD6"
            && legacy_q["record"]["facts"]["lines"][0]["tax_rate"] == "6",
        "quotation saved with active OLD6 before deactivation",
    )?;

    // Deactivate OLD6 in the provider table.
    {
        let client = db.get_mut().await?;
        client
            .execute(
                "UPDATE walkthrough_sales_tax_codes SET active = false WHERE tenant_id = 1 AND company_id = 1 AND code = 'OLD6'",
                &[],
            )
            .await?;
    }
    db.release();

    // g1. Reading succeeds.
    let read_legacy = sales
        .get(db, &manager, COMPANY, "quotation", legacy_id)
        .await?;
    check(
        read_legacy.facts["lines"][0]["tax_code"] == "OLD6"
            && read_legacy.facts["lines"][0]["tax_rate"] == "6",
        "deactivated OLD6 quotation stays readable",
    )?;

    // g2. Header-only update (omitting lines) succeeds.
    let hdr_upd = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.update",
        json!({
            "company_id": COMPANY,
            "id": legacy_id,
            "revision": read_legacy.revision,
            "reference": "TAX-LEGACY-Q-HDR"
        }),
    )
    .await?;
    let rev = hdr_upd["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    check(
        hdr_upd["record"]["facts"]["lines"][0]["tax_code"] == "OLD6"
            && hdr_upd["record"]["facts"]["reference"] == "TAX-LEGACY-Q-HDR",
        "header-only update preserves deactivated OLD6 line",
    )?;

    // g3. patch_lines updating quantity on the legacy line succeeds, and adding a new
    //     line with sst8 (omitted rate) auto-fills SST8 / 8%.
    let patched = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": legacy_id,
            "revision": rev,
            "changes": [
                {"action": "update", "line_number": 1, "quantity": "4"},
                {"action": "add", "description": "New Active Item", "quantity": "1", "unit": "pcs", "unit_price": "100.00", "tax_code": "sst8"}
            ]
        }),
    )
    .await?;
    let rev = patched["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    check(
        patched["record"]["facts"]["lines"][0]["tax_code"] == "OLD6"
            && patched["record"]["facts"]["lines"][0]["quantity"] == "4"
            && patched["record"]["facts"]["lines"][1]["tax_code"] == "SST8"
            && patched["record"]["facts"]["lines"][1]["tax_rate"] == "8",
        "patch_lines updates quantity on deactivated OLD6 line and auto-fills SST8/8% on added line",
    )?;

    // g4. patch_lines changing line 2's tax_code from SST8 to sst6 (omitting tax_rate) auto-fills 6%!
    let patched_code = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": legacy_id,
            "revision": rev,
            "changes": [
                {"action": "update", "line_number": 2, "tax_code": "sst6"}
            ]
        }),
    )
    .await?;
    let rev = patched_code["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    check(
        patched_code["record"]["facts"]["lines"][1]["tax_code"] == "SST6"
            && patched_code["record"]["facts"]["lines"][1]["tax_rate"] == "6",
        "patch_lines changing tax_code to sst6 with omitted tax_rate auto-fills SST6/6%",
    )?;

    // g5. Full lines replacement keeping legacy OLD6/6% unchanged succeeds.
    let full_keep = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.update",
        json!({
            "company_id": COMPANY,
            "id": legacy_id,
            "revision": rev,
            "lines": [
                {"description": "Legacy Taxed Item (renamed)", "quantity": "4", "unit": "pcs", "unit_price": "50.00", "tax_code": "OLD6", "tax_rate": "6"},
                {"description": "New Active Item", "quantity": "1", "unit": "pcs", "unit_price": "100.00", "tax_code": "SST6", "tax_rate": "6"}
            ]
        }),
    )
    .await?;
    let rev = full_keep["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    check(
        full_keep["record"]["facts"]["lines"][0]["tax_code"] == "OLD6"
            && full_keep["record"]["facts"]["lines"][0]["description"]
                == "Legacy Taxed Item (renamed)",
        "full lines update keeping (OLD6, 6) unchanged succeeds",
    )?;

    // g6. Adding a SECOND brand-new line with deactivated OLD6/6% is refused (bag consumes only 1).
    let dup_retired = write_err(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.update",
        json!({
            "company_id": COMPANY,
            "id": legacy_id,
            "revision": rev,
            "lines": [
                {"description": "Legacy Taxed Item (renamed)", "quantity": "4", "unit": "pcs", "unit_price": "50.00", "tax_code": "OLD6", "tax_rate": "6"},
                {"description": "Sneaky second OLD6 line", "quantity": "1", "unit": "pcs", "unit_price": "10.00", "tax_code": "OLD6", "tax_rate": "6"}
            ]
        }),
    )
    .await
    .expect_err("adding a second line with retired OLD6 must be refused");
    check(
        extract_field_error(&dup_retired, "tax_code").is_some_and(|m| m.contains("OLD6")),
        "adding a new line with retired OLD6 on update is refused",
    )?;

    // g7. Changing the legacy line to an unknown code or mismatched rate is refused.
    let bad_patch_code = write_err(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": legacy_id,
            "revision": rev,
            "changes": [{"action": "update", "line_number": 1, "tax_code": "NOPE"}]
        }),
    )
    .await
    .expect_err("changing legacy line to NOPE must be refused");
    check(
        extract_field_error(&bad_patch_code, "tax_code").is_some_and(|m| m.contains("NOPE")),
        "patch_lines changing legacy line to unknown NOPE is refused",
    )?;

    let bad_patch_rate = write_err(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": legacy_id,
            "revision": rev,
            "changes": [{"action": "update", "line_number": 1, "tax_rate": "8"}]
        }),
    )
    .await
    .expect_err("changing rate on retired OLD6 line must be refused");
    check(
        extract_field_error(&bad_patch_rate, "tax_code").is_some_and(|m| m.contains("OLD6")),
        "patch_lines changing rate on retired OLD6 line is refused",
    )?;

    // g8. Duplicating the legacy quotation succeeds cleanly.
    let dup = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.duplicate",
        json!({"company_id": COMPANY, "id": legacy_id}),
    )
    .await?;
    check(
        dup["record"]["facts"]["lines"][0]["tax_code"] == "OLD6",
        "duplicating a quotation with a deactivated tax code succeeds",
    )?;

    // (h) UI/HTML & Worksheet proof:
    //     1. Detail page renders active tax codes badge strip (SST6 6%, SST8 8%, NONE 0%)
    //        and does NOT list deactivated OLD6 in active badges.
    //     2. Worksheet save_grid_lines keeps legacy OLD6/6% line unchanged AND auto-fills
    //        a newly added row with `sst8` + blank `tax_rate`, while refusing `NOPE`.
    //     3. Create quotation form renders `<select>` with active tax codes and syncs rate.
    let login = users
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let credential = login.token;

    let path = HashMap::from([("id".into(), legacy_id.to_string())]);
    let query = HashMap::new();
    let detail_html = pages
        .0
        .render(PageRequest {
            db,
            operation: "quotation",
            scope: Some(&manager),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .html;
    check(
        detail_html.contains("SST6 6%")
            && detail_html.contains("SST8 8%")
            && detail_html.contains("NONE 0%"),
        "draft quotation detail page renders active company tax codes (SST6 6%, SST8 8%, NONE 0%)",
    )?;

    // Worksheet save_grid_lines: preserve OLD6/6% + auto-fill sst8 with blank tax_rate.
    let ws_rows = json!([
        {
            "description": "Legacy Taxed Item (worksheet)",
            "quantity": "4",
            "unit": "pcs",
            "unit_price": "50.00",
            "tax_code": "OLD6",
            "tax_rate": "6"
        },
        {
            "description": "Worksheet Auto-fill Item",
            "quantity": "2",
            "unit": "pcs",
            "unit_price": "25.00",
            "tax_code": "sst8",
            "tax_rate": ""
        }
    ])
    .to_string();
    let ws_html = send_grid_lines(
        &pages,
        &contracts,
        db,
        &manager,
        &credential,
        "quotation",
        legacy_id,
        &ws_rows,
    )
    .await?;
    let after_ws = sales
        .get(db, &manager, COMPANY, "quotation", legacy_id)
        .await?;
    check(
        !ws_html.contains("Some line values could not be saved")
            && after_ws.facts["lines"][0]["tax_code"] == "OLD6"
            && after_ws.facts["lines"][1]["tax_code"] == "SST8"
            && after_ws.facts["lines"][1]["tax_rate"] == "8",
        "Worksheet save_grid_lines preserves legacy OLD6 and auto-fills sst8 -> SST8 / 8%",
    )?;

    // Worksheet save_grid_lines with unknown tax code NOPE surfaces exact error in flash.
    let bad_ws_rows = json!([{
        "description": "Bad worksheet tax",
        "quantity": "1",
        "unit": "pcs",
        "unit_price": "10.00",
        "tax_code": "NOPE",
        "tax_rate": "6"
    }])
    .to_string();
    let bad_ws_html = send_grid_lines(
        &pages,
        &contracts,
        db,
        &manager,
        &credential,
        "quotation",
        legacy_id,
        &bad_ws_rows,
    )
    .await?;
    check(
        bad_ws_html.contains("Some line values could not be saved")
            && bad_ws_html.contains("Unknown tax code"),
        "Worksheet save_grid_lines surfaces clear tax-code refusal message in flash",
    )?;

    // New Quotation create form renders tax_code as <select> with active codes and syncs tax_rate on change.
    let list_path = HashMap::new();
    let mut list_state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "quotations",
            scope: Some(&manager),
            path: &list_path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let _ = list_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &credential,
            input: LiveInput::Params(&query),
        })
        .await?;
    let new_body = list_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &credential,
            input: LiveInput::Event(&json!({"type": "new"})),
        })
        .await?;
    check(
        new_body.html.contains("SST6 — Sales Tax 6%")
            && !new_body.html.contains("Sales Tax 6% (6%)")
            && new_body.html.contains("SST8 — Service Tax 8%")
            && !new_body.html.contains("Service Tax 8% (8%)")
            && new_body.html.contains("NONE (0%)")
            && new_body.html.contains("form[line_0_tax_code]"),
        "New quotation form renders active tax codes in line_0_tax_code select",
    )?;

    let draft_body = list_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &credential,
            input: LiveInput::Event(&json!({
                "type": "draft",
                "form[company_id]": COMPANY.to_string(),
                "form[line_0_tax_code]": "SST8",
                "form[line_0_tax_rate]": ""
            })),
        })
        .await?;
    check(
        draft_body.html.contains("name=\"form[line_0_tax_rate]\"")
            && draft_body.html.contains("value=\"8\""),
        "Selecting SST8 in the quotation form auto-populates line_0_tax_rate with 8",
    )?;

    // A counter sale line with `tax_code: null` is 0%; only an absent key takes
    // the product default.
    let taxed_product = write(
        db,
        &plans,
        &manager,
        "core.product.create",
        json!({"code": "TAX-COUNTER", "name": "Taxed counter bun", "kind": "goods", "base_unit": "piece"}),
    )
    .await?;
    let taxed_product_id = taxed_product["id"].as_i64().ok_or(Error::Invalid)?;
    write(
        db,
        &plans,
        &manager,
        "commerce.sales.product_rule.save",
        json!({"company_id": COMPANY, "product_id": taxed_product_id, "default_tax_code": "SST6"}),
    )
    .await?;
    let counter = write(
        db,
        &plans,
        &manager,
        "commerce.sales.counter_sale.post",
        json!({
            "company_id": COMPANY,
            "currency_code": "MYR",
            "prices_include_tax": false,
            "lines": [
                {"product_id": taxed_product_id, "quantity": "1", "unit_price": "100.00", "tax_code": null},
                {"product_id": taxed_product_id, "quantity": "1", "unit_price": "100.00"}
            ]
        }),
    )
    .await?;
    let counter_facts = &counter["order"]["facts"];
    check(
        counter_facts["lines"][0]["tax_total"] == "0.00"
            && counter_facts["lines"][1]["tax_total"] == "6.00"
            && counter_facts["total"] == "206.00",
        "a counter sale line with tax_code null is 0% while an omitted one takes the 6% default",
    )?;

    // The New sales order form sends every blank tax code as null; posting it
    // as a counter sale still takes the product default.
    let empty = HashMap::new();
    let mut order_state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "orders",
            scope: Some(&manager),
            path: &empty,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let _ = order_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &credential,
            input: LiveInput::Params(&empty),
        })
        .await?;
    let _ = order_state
        .update(LiveRequest {
            db,
            scope: &manager,
            credential: &credential,
            input: LiveInput::Event(&json!({"type": "new"})),
        })
        .await?;
    let posted = json!({
        "type": "create_order",
        "intent": "post_counter_sale",
        "form[company_id]": COMPANY.to_string(),
        "form[currency_code]": "MYR",
        "form[reference]": "FORM-COUNTER-TAX",
        "form[line_0_product]": format!("product:{taxed_product_id}"),
        "form[line_0_description]": "Form counter bun",
        "form[line_0_quantity]": "1",
        "form[line_0_unit]": "piece",
        "form[line_0_unit_price]": "100.00",
        "form[line_0_tax_code]": "",
    });
    page_write::during(
        page_write::Event {
            service: "commerce/sales.pages",
            name: "create_order".into(),
            permit: contracts.permit("commerce/sales.pages", "create_order"),
        },
        order_state.update(LiveRequest {
            db,
            scope: &manager,
            credential: &credential,
            input: LiveInput::Event(&posted),
        }),
    )
    .await?;
    let form_facts: Value = {
        let client = db.get().await?;
        client
            .query_one(
                "SELECT facts FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order' AND facts->>'reference'='FORM-COUNTER-TAX'",
                &[&TENANT, &COMPANY],
            )
            .await?
            .get(0)
    };
    db.release();
    check(
        form_facts["lines"][0]["tax_code"] == "SST6" && form_facts["lines"][0]["tax_total"] == "6.00",
        "posting the New sales order form as a counter sale applies the default tax code to a blank line",
    )?;

    // Also prove empty active catalog (`Ok(Some([]))`) still accepts NONE/blank 0%
    // while refusing unknown codes with a clear "no active tax codes" message.
    {
        let client = db.get_mut().await?;
        client
            .execute(
                "UPDATE walkthrough_sales_tax_codes SET active = false WHERE tenant_id = 1 AND company_id = 1",
                &[],
            )
            .await?;
    }
    db.release();
    let empty_zero = write(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "reference": "TAX-EMPTY-CAT-ZERO",
            "lines": [{"description": "Zero in empty catalog", "quantity": "1", "unit": "pcs", "unit_price": "10.00", "tax_code": "NONE"}]
        }),
    )
    .await?;
    check(
        empty_zero["record"]["facts"]["lines"][0]["tax_code"] == "NONE"
            && empty_zero["record"]["facts"]["lines"][0]["tax_rate"] == "0",
        "company with zero active tax codes still accepts NONE (0%)",
    )?;
    let empty_unknown = write_err(
        db,
        &plans,
        &manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "lines": [{"description": "Unknown in empty catalog", "quantity": "1", "unit": "pcs", "unit_price": "10.00", "tax_code": "SST6", "tax_rate": "6"}]
        }),
    )
    .await
    .expect_err("unknown code in empty catalog must be refused");
    check(
        extract_field_error(&empty_unknown, "tax_code")
            .is_some_and(|m| m.contains("no active tax codes")),
        "company with zero active tax codes refuses unknown code with clear message",
    )?;

    println!("ALL TAX-CODES WALKTHROUGH CHECKS PASSED");
    Ok(())
}
