//! Commerce sales: product-backed quotations, sales orders, deliveries,
//! returns, trade terms, customer price tiers, shipping metadata and custom fields.
//! Pages and agents share the reviewed contracts in operations. Loading a record
//! from another system, and finishing that record, are in-code write ports.
mod by_item;
mod catalog;
mod companies;
mod contributions;
mod counter_sale;
mod counter_settings;
mod counter_tenders;
mod custom;
mod delivery;
mod delivery_layout;
mod delivery_lots;
mod duplicate;
mod external;
mod follow_up;
mod from_quotation;
mod handoff;
mod history;
mod invoice;
mod issuing;
mod line;
mod line_patch;
mod margin;
mod operations;
mod operations_catalog;
mod operations_read;
mod packing_subscriber;
mod plan_refs;
mod prepare;
mod print;
mod product_rules;
mod quotation_email;
mod quotation_layout;
mod quotation_mail_worker;
mod quotation_print;
mod receipt_layout;
mod receipt_print;
mod records;
mod returns;
mod shipments;
mod shipping;
mod store;
mod tax;
mod transitions;
mod web;

use bilibi_agent_api::OperationClient;
use bilibi_database::{Db, Error, Result};
use bilibi_ports::{Ports, TaxCode};
use bilibi_tenancy::Scope;
use serde_json::Value;
use std::sync::Arc;

pub const MODULE: &str = "commerce/sales";
pub const SERVICE: &str = "commerce/sales.sales";
pub const VIEW: &str = "commerce.sales.view";
pub const MARGIN_VIEW: &str = "commerce.sales.margin.view";
pub const MANAGE: &str = "commerce.sales.manage";
pub const CONFIRM: &str = "commerce.sales.confirm";
pub const RETURNS_MANAGE: &str = "commerce.sales.returns.manage";
pub const COUNTER_REVERSE: &str = "commerce.sales.counter.reverse";
pub const SETTINGS_MANAGE: &str = "commerce.sales.settings.manage";

/// A stored document. Facts contain exact decimal strings. Confirmed document
/// facts and lines are immutable; revision fences every update and status transition.
#[derive(Clone, Debug)]
pub struct Record {
    pub id: i64,
    pub revision: i64,
    pub company_id: i64,
    pub kind: String,
    pub code: String,
    pub status: String,
    pub facts: Value,
    pub shipping: Value,
    pub custom_fields: Value,
    pub external_source: Option<String>,
    pub external_reference: Option<String>,
    pub external_on: Option<String>,
    pub undone_return_id: Option<i64>,
    pub undone_return_number: Option<String>,
}
impl Record {
    pub(crate) fn is_counter_order(&self) -> bool {
        self.facts.get("counter_sale") == Some(&Value::Bool(true))
    }

    pub fn snapshot(&self) -> Value {
        let mut v = serde_json::json!({
            "id": self.id,
            "number": self.code,
            "revision": self.revision,
            "kind": self.kind,
            "code": self.code,
            "status": self.status,
            "facts": self.facts,
        });
        if self.kind == "order" {
            v["shipping"] = self.shipping.clone();
        }
        if matches!(self.kind.as_str(), "quotation" | "order") {
            v["custom_fields"] = self.custom_fields.clone();
        }
        if let Some(source) = &self.external_source {
            v["external_source"] = serde_json::json!(source);
            v["external_reference"] = serde_json::json!(self.external_reference);
            v["external_on"] = serde_json::json!(self.external_on);
        }
        if let Some(return_id) = self.undone_return_id {
            v["undone"] = serde_json::json!(true);
            v["undone_return_id"] = serde_json::json!(return_id);
            v["undone_return_number"] = serde_json::json!(self.undone_return_number);
        }
        v
    }
}

/// The read facade. Write callers use the registered operation contracts,
/// which authorize and validate on the audited transaction they receive.
#[derive(Clone)]
pub struct Sales {
    pub(crate) ports: Arc<Ports>,
}

impl Sales {
    pub(crate) fn new(ports: Arc<Ports>) -> Self {
        Self { ports }
    }

    /// Whether a mounted module supplies the company tax-code catalog port.
    pub fn tax_codes_available(&self) -> bool {
        self.ports.tax_codes_available()
    }

    /// Lists a company's active tax codes from the mounted `base/ports.tax_codes`
    /// provider after proving the caller can view that company in Sales.
    /// Returns `Ok(None)` when no tax-code catalog provider is mounted.
    pub async fn tax_codes(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
    ) -> Result<Option<Vec<TaxCode>>> {
        if company < 1 {
            return Err(Error::NotFound);
        }
        let client = db.get().await?;
        bilibi_company::authorize_work_target(&**client, scope, company, VIEW).await?;
        self.ports.tax_codes(&**client, scope, company).await
    }
    pub async fn list(
        &self,
        db: &Db,
        scope: &Scope,
        companies: &[i64],
        kind: &str,
        search: &str,
        status: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<Record>> {
        if companies.iter().any(|company| *company < 1) {
            return Err(Error::NotFound);
        }
        let client = db.get().await?;
        if companies.is_empty() {
            return Ok(Vec::new());
        }
        for company in companies {
            bilibi_company::authorize_work_target(&**client, scope, *company, VIEW).await?;
        }
        store::list(
            &**client,
            scope.tenant(),
            companies,
            kind,
            search,
            status,
            limit.clamp(1, 100),
            offset.max(0),
        )
        .await
    }
    pub async fn get(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        kind: &str,
        id: i64,
    ) -> Result<Record> {
        if company < 1 {
            return Err(Error::NotFound);
        }
        let client = db.get().await?;
        bilibi_company::authorize_work_target(&**client, scope, company, VIEW).await?;
        let mut record = store::get(&**client, scope.tenant(), company, kind, id)
            .await?
            .ok_or(Error::NotFound)?;
        if kind == "order" {
            delivery::progress(&**client, scope, company, &mut record).await?;
            returns::progress(&**client, scope, company, &mut record).await?;
        }
        Ok(record)
    }
    pub async fn history(
        &self,
        db: &Db,
        scope: &Scope,
        company: i64,
        id: i64,
    ) -> Result<Vec<Value>> {
        if company < 1 {
            return Err(Error::NotFound);
        }
        let client = db.get().await?;
        bilibi_company::authorize_work_target(&**client, scope, company, VIEW).await?;
        store::history(&**client, scope.tenant(), company, id).await
    }

    /// Companies the sales pages list for `scope`: document, price and terms.
    pub async fn page_companies(&self, db: &Db, scope: &Scope) -> Result<Vec<i64>> {
        let client = db.get().await?;
        let listed = companies::allowed(&**client, scope, VIEW).await?;
        Ok(listed.into_iter().map(|company| company.id).collect())
    }

    /// Duplicate an existing quotation (in any status) into a new draft quotation,
    /// optionally overriding customer, contact, target company, pricing date,
    /// validity date, reference, trade terms or custom fields.
    pub async fn duplicate_quotation(
        &self,
        tx: &mut bilibi_database::MutationTransaction<'_>,
        scope: &Scope,
        input: &Value,
    ) -> bilibi_agent_api::Result<Record> {
        duplicate::commit_copy(tx, scope, "quotation", input).await
    }

    /// Copy an existing sales order (in any status) into a new draft quotation,
    /// optionally overriding customer, contact, target company, pricing date,
    /// validity date, reference, trade terms or custom fields.
    pub async fn copy_order_to_quotation(
        &self,
        tx: &mut bilibi_database::MutationTransaction<'_>,
        scope: &Scope,
        input: &Value,
    ) -> bilibi_agent_api::Result<Record> {
        duplicate::commit_copy(tx, scope, "order", input).await
    }

    /// Add, update, or remove individual lines on a draft quotation without
    /// resending untouched lines.
    pub async fn patch_quotation_lines(
        &self,
        tx: &mut bilibi_database::MutationTransaction<'_>,
        scope: &Scope,
        input: &Value,
    ) -> bilibi_agent_api::Result<Record> {
        line_patch::commit(tx, scope, "quotation", input).await
    }

    /// Add, update, or remove individual lines on a draft sales order without
    /// resending untouched lines.
    pub async fn patch_order_lines(
        &self,
        tx: &mut bilibi_database::MutationTransaction<'_>,
        scope: &Scope,
        input: &Value,
    ) -> bilibi_agent_api::Result<Record> {
        line_patch::commit(tx, scope, "order", input).await
    }

    /// Queue an email to the customer with the quotation PDF attached.
    /// Automatically transitions a draft quotation to sent; resending an
    /// already-sent quotation keeps its sent status.
    pub async fn send_quotation_email(
        &self,
        tx: &mut bilibi_database::MutationTransaction<'_>,
        scope: &Scope,
        input: &Value,
    ) -> bilibi_agent_api::Result<Value> {
        quotation_email::commit(tx, scope, input).await
    }
}
/// Writes prove the work company through Core Company. Company 0 is never one.
/// A customer company the caller can already see is named on `company_id`.
/// Any other refusal is unchanged.
pub(crate) async fn authorize(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    key: &str,
) -> bilibi_agent_api::Result<()> {
    if company < 1 {
        return Err(Error::NotFound.into());
    }
    match bilibi_company::authorize_work_target(client, scope, company, key).await {
        Ok(_) => Ok(()),
        Err(error) => issuing::explain(client, scope, company, key, error).await,
    }
}
