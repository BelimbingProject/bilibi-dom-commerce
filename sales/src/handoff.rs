//! `commerce/sales.quotation_create`: the write port another Domain calls to
//! raise a draft quotation inside its own write (`base/ports`, "A port that
//! writes"). It runs the same reviewed contract as the page and agents,
//! `commerce.sales.quotation.create`, for the caller's own person, so every
//! check and the audit are that contract's. The request and answer are
//! documented in the README, "Quotations from another Domain".
use crate::{operations, MODULE};
use bilibi_agent_api::Error as OperationError;
use bilibi_database::{Error, MutationTransaction, Result};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_ports::{answer, request, PortFuture, PortWriter, Value, WritePort, WRITE_PORTS};
use bilibi_tenancy::Scope;
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    company_id: i64,
    customer_kind: String,
    customer_id: i64,
    currency_code: String,
    valid_until: String,
    #[serde(default)]
    reference: String,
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
    tax_code: String,
    tax_rate: String,
}

#[derive(Serialize)]
struct Refusal {
    field: String,
    message: String,
}
/// Exactly one of the two is set.
#[derive(Default, Serialize)]
struct Answer {
    #[serde(skip_serializing_if = "Option::is_none")]
    quotation: Option<Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    refused: Vec<Refusal>,
}

fn refused(field: &str, message: &str) -> Result<Value> {
    answer(&Answer {
        refused: vec![Refusal {
            field: field.into(),
            message: message.into(),
        }],
        ..Answer::default()
    })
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

async fn create(tx: &mut MutationTransaction<'_>, scope: &Scope, body: Value) -> Result<Value> {
    let Request {
        company_id,
        customer_kind,
        customer_id,
        currency_code,
        valid_until,
        reference,
        lines,
    } = request(body)?;
    // The contract names its customer by Core code; the caller holds the
    // record's ID. The contract then checks the customer for this person.
    let party = match customer_kind.as_str() {
        "company" => OrganisationId::new(customer_id)
            .ok()
            .map(PartyId::Organisation),
        "person" => PersonId::new(customer_id).ok().map(PartyId::Person),
        _ => None,
    };
    let Some(party) = party else {
        return refused("customer_kind", "Choose Company or Person.");
    };
    let identity = match operations::services()
        .map_err(failure)?
        .parties
        .party_identity(tx.sql(), scope, party)
        .await
    {
        Ok(identity) => identity,
        Err(Error::NotFound) => {
            return refused(
                "customer_id",
                "That Core company or person is not available.",
            )
        }
        Err(error) => return Err(error),
    };
    let lines: Vec<Value> = lines
        .into_iter()
        .map(|line| {
            let mut value = json!({
                "quantity": line.quantity,
                "tax_code": line.tax_code,
                "tax_rate": line.tax_rate,
            });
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
    let input = json!({
        "company_id": company_id,
        "customer_kind": customer_kind,
        "customer_code": identity.code,
        "currency_code": currency_code,
        "valid_until": valid_until,
        "reference": reference,
        "lines": lines,
    });
    // Decide every refusal the person can correct before the first write.
    match operations::preview_quotation(tx, scope, &input).await {
        Ok(()) => {}
        Err(OperationError::InvalidInput(fields)) => {
            return answer(&Answer {
                refused: fields
                    .into_iter()
                    .flat_map(|(field, messages)| {
                        messages.into_iter().map(move |message| Refusal {
                            field: field.clone(),
                            message,
                        })
                    })
                    .collect(),
                ..Answer::default()
            });
        }
        Err(error) => return Err(failure(error)),
    }
    let record = operations::create_quotation(tx, scope, &input)
        .await
        .map_err(failure)?;
    answer(&Answer {
        quotation: Some(json!({
            "id": record["id"],
            "number": record["code"],
            "status": record["status"],
            "currency_code": record["facts"]["currency_code"],
            "subtotal": record["facts"]["subtotal"],
            "tax_total": record["facts"]["tax_total"],
            "total": record["facts"]["total"],
        })),
        ..Answer::default()
    })
}

struct QuotationCreate;
impl PortWriter for QuotationCreate {
    fn write<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        body: Value,
    ) -> PortFuture<'a> {
        Box::pin(create(tx, scope, body))
    }
}
inventory::submit! { Contribution::new(WRITE_PORTS, "commerce/sales.quotation_create", Provenance { module: MODULE, source: file!(), line: line!() }, &WritePort { writer: &QuotationCreate }) }
