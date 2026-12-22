//! Draft quotation and sales order write ports. Each runs its reviewed
//! creation contract on the caller's transaction and scope. The Sales README
//! documents the requests and answers.
use crate::{operations, MANAGE, MODULE};
use bilibi_agent_api::{Error as OperationError, OperationClient};
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_ports::{answer, request, PortFuture, PortWriter, Value, WritePort, WRITE_PORTS};
use bilibi_tenancy::{ProofClient, ProofFuture, ReadClient, Scope};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Copy)]
enum DraftCreate {
    Quotation,
    Order,
}

impl DraftCreate {
    fn action(self) -> &'static str {
        match self {
            Self::Quotation => "quotation.create",
            Self::Order => "order.create",
        }
    }
}

/// A caller's open write as the contract's preview client. The preview reads
/// through the transaction itself, so it sees what the write has done so far
/// and takes no second connection.
struct OnWrite<'a, 'b>(&'a tokio_postgres::Transaction<'b>);
impl ProofClient for OnWrite<'_, '_> {
    fn query_opt<'a>(
        &'a self,
        sql: &'a str,
        params: &'a [&'a (dyn tokio_postgres::types::ToSql + Sync)],
    ) -> ProofFuture<'a, Option<tokio_postgres::Row>> {
        Box::pin(async move { Ok(self.0.query_opt(sql, params).await?) })
    }
}
impl ReadClient for OnWrite<'_, '_> {
    fn query<'a>(
        &'a self,
        sql: &'a str,
        params: &'a [&'a (dyn tokio_postgres::types::ToSql + Sync)],
    ) -> ProofFuture<'a, Vec<tokio_postgres::Row>> {
        Box::pin(async move { Ok(self.0.query(sql, params).await?) })
    }
}
impl OperationClient for OnWrite<'_, '_> {
    fn sql_client(&self) -> ProofFuture<'_, &tokio_postgres::Client> {
        Box::pin(async move { Ok(self.0.client()) })
    }
    fn transaction(&self) -> Option<&tokio_postgres::Transaction<'_>> {
        Some(self.0)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct QuotationRequest {
    company_id: i64,
    customer_kind: String,
    customer_id: i64,
    #[serde(default)]
    contact_id: Option<i64>,
    currency_code: String,
    valid_until: String,
    #[serde(default)]
    reference: String,
    #[serde(default)]
    lines: Vec<Line>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OrderRequest {
    company_id: i64,
    customer_kind: String,
    customer_id: i64,
    currency_code: String,
    delivery_date: String,
    #[serde(default)]
    lines: Vec<Line>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Line {
    #[serde(default)]
    product_id: Option<i64>,
    #[serde(default)]
    description: String,
    quantity: String,
    #[serde(default)]
    unit: String,
    #[serde(default)]
    unit_price: String,
    #[serde(default)]
    tax_code: Option<String>,
    #[serde(default)]
    tax_rate: Option<String>,
}

#[derive(Serialize)]
struct Refusal {
    field: String,
    message: String,
}
fn refuse(fields: impl IntoIterator<Item = Refusal>) -> Result<Value> {
    answer(&json!({"refused": fields.into_iter().collect::<Vec<_>>()}))
}

fn refused(field: &str, message: &str) -> Result<Value> {
    refuse([Refusal {
        field: field.into(),
        message: message.into(),
    }])
}

/// Only a refusal the person can correct crosses as an answer; anything else
/// is the port's error and ends the caller's write.
fn failure(error: OperationError) -> Error {
    match error {
        OperationError::Forbidden => Error::Forbidden,
        OperationError::NotFound => Error::NotFound,
        OperationError::InvalidInput(_) => Error::Invalid,
        OperationError::Backend(error) => error,
        _ => Error::Internal,
    }
}

async fn create(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    draft: DraftCreate,
    customer_id: i64,
    lines: Vec<Line>,
    mut input: Value,
) -> Result<Value> {
    // Deny access before giving feedback about the request.
    let company_id = input["company_id"].as_i64().ok_or(Error::Internal)?;
    if let Err(error) = crate::authorize(tx.sql(), scope, company_id, MANAGE).await {
        return match error {
            OperationError::InvalidInput(fields) => {
                refuse(fields.into_iter().flat_map(|(field, messages)| {
                    messages.into_iter().map(move |message| Refusal {
                        field: field.clone(),
                        message,
                    })
                }))
            }
            error => Err(failure(error)),
        };
    }
    if matches!(draft, DraftCreate::Order) {
        let date = input["shipping"]["eta"].as_str().ok_or(Error::Internal)?;
        if date.len() != 10 || date.parse::<jiff::civil::Date>().is_err() {
            return refused("delivery_date", "Enter a date as YYYY-MM-DD.");
        }
    }
    let customer_kind = input["customer_kind"].as_str().ok_or(Error::Internal)?;
    let services = operations::services().map_err(failure)?;
    // The contract names its customer by Core code; the caller holds the
    // record's ID. The person must be able to select that record before its
    // code is looked up, so a missing and a hidden one are refused alike.
    let party = match customer_kind {
        "company" => OrganisationId::new(customer_id)
            .ok()
            .map(PartyId::Organisation),
        "person" => PersonId::new(customer_id).ok().map(PartyId::Person),
        _ => return refused("customer_kind", "Choose Company or Person."),
    };
    let unavailable = || {
        refused(
            "customer_id",
            "That Core company or person is not available.",
        )
    };
    let Some(party) = party else {
        return unavailable();
    };
    if services
        .records
        .check(tx.sql(), scope, customer_kind, &customer_id.to_string())
        .await?
        .is_err()
    {
        return unavailable();
    }
    let identity = match services
        .parties
        .party_identity(tx.sql(), scope, party)
        .await
    {
        Ok(identity) => identity,
        Err(Error::NotFound) => return unavailable(),
        Err(error) => return Err(error),
    };
    let lines: Vec<Value> = lines
        .into_iter()
        .map(|line| {
            let mut value = json!({
                "quantity": line.quantity,
            });
            if let Some(tax_rate) = line
                .tax_rate
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                value["tax_rate"] = json!(tax_rate);
            }
            if let Some(tax_code) = line
                .tax_code
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                value["tax_code"] = json!(tax_code);
            }
            if let Some(product) = line.product_id {
                value["product_id"] = json!(product);
            }
            // An empty text means "not given": the contract then takes the
            // product's own name, unit and price.
            for (key, text) in [
                ("description", line.description),
                ("unit", line.unit),
                ("unit_price", line.unit_price),
            ] {
                if !text.trim().is_empty() {
                    value[key] = json!(text.trim());
                }
            }
            value
        })
        .collect();
    input["customer_code"] = json!(identity.code);
    input["lines"] = json!(lines);

    // Decide every refusal the person can correct before the first write.
    match operations::preview_write(draft.action(), &OnWrite(tx.sql()), scope, &input).await {
        Ok(_) => {}
        Err(OperationError::InvalidInput(fields)) => {
            return refuse(fields.into_iter().flat_map(|(mut field, messages)| {
                if field == "customer_code" {
                    field = "customer_id".into();
                }
                messages.into_iter().map(move |message| Refusal {
                    field: field.clone(),
                    message,
                })
            }));
        }
        Err(error) => return Err(failure(error)),
    }
    let mut output = operations::commit_write(draft.action(), tx, scope, &input)
        .await
        .map_err(failure)?;
    let record = output["record"].take();
    match draft {
        DraftCreate::Quotation => answer(&json!({
            "quotation": {
                "id": record["id"],
                "number": record["code"],
                "status": record["status"],
                "currency_code": record["facts"]["currency_code"],
                "subtotal": record["facts"]["subtotal"],
                "tax_total": record["facts"]["tax_total"],
                "total": record["facts"]["total"],
            }
        })),
        DraftCreate::Order => {
            let id = record["id"].as_i64().ok_or(Error::Internal)?;
            answer(&json!({"order_id": id}))
        }
    }
}

struct QuotationCreate;
impl PortWriter for QuotationCreate {
    fn write<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        body: Value,
    ) -> PortFuture<'a> {
        Box::pin(async move {
            let QuotationRequest {
                company_id,
                customer_kind,
                customer_id,
                contact_id,
                currency_code,
                valid_until,
                reference,
                lines,
            } = request(body)?;
            let mut input = json!({
                "company_id": company_id,
                "customer_kind": customer_kind,
                "currency_code": currency_code,
                "valid_until": valid_until,
                "reference": reference,
            });
            if let Some(contact_id) = contact_id {
                input["contact_id"] = json!(contact_id);
            }
            create(tx, scope, DraftCreate::Quotation, customer_id, lines, input).await
        })
    }
}
inventory::submit! { Contribution::new(WRITE_PORTS, "commerce/sales.quotation_create", Provenance { module: MODULE, source: file!(), line: line!() }, &WritePort { writer: &QuotationCreate }) }

struct OrderCreate;
impl PortWriter for OrderCreate {
    fn write<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        body: Value,
    ) -> PortFuture<'a> {
        Box::pin(async move {
            let OrderRequest {
                company_id,
                customer_kind,
                customer_id,
                currency_code,
                delivery_date,
                lines,
            } = request(body)?;
            create(
                tx,
                scope,
                DraftCreate::Order,
                customer_id,
                lines,
                json!({
                    "company_id": company_id,
                    "customer_kind": customer_kind,
                    "currency_code": currency_code,
                    "shipping": {"eta": delivery_date.trim()},
                }),
            )
            .await
        })
    }
}
inventory::submit! { Contribution::new(WRITE_PORTS, "commerce/sales.order_create", Provenance { module: MODULE, source: file!(), line: line!() }, &WritePort { writer: &OrderCreate }) }
