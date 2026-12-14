//! Proof of the write port `commerce/sales.quotation_create`: another Domain
//! raises a draft quotation inside its own write. The walkthrough is the
//! consumer: it names only the port ID and the documented JSON shape.
use crate::{check, COMPANY, TENANT};
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_ports::{PortError, Ports};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

const PORT: &str = "commerce/sales.quotation_create";

fn request(customer: i64, valid_until: &str) -> Value {
    json!({
        "company_id": COMPANY,
        "customer_kind": "company",
        "customer_id": customer,
        "currency_code": "MYR",
        "valid_until": valid_until,
        "reference": "Q-1001",
        "lines": [{
            "description": "Handed-off Widget",
            "quantity": "3",
            "unit": "pcs",
            "unit_price": "19.99",
            "tax_code": "SST",
            "tax_rate": "8"
        }]
    })
}

/// A port error the walkthrough did not expect, printed before it fails.
fn refusal(error: PortError) -> Error {
    println!("FAILED: the quotation port answered {error:?}");
    Error::Invalid
}

pub(crate) async fn run(
    db: &mut Db,
    services: &Services,
    checking: &bilibi_walkthrough_fixture::Checking,
    manager: &Scope,
    outsider: &Scope,
) -> Result<()> {
    let ports = services.get::<Ports>(bilibi_ports::SERVICE)?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    check(ports.writable(PORT), "the quotation write port is mounted")?;
    let customer: i64 = checking
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=$1 AND code='company_002'",
            &[&TENANT],
        )
        .await?
        .get(0);
    let count = async || -> Result<i64> {
        Ok(checking
            .query_one(
                "SELECT count(*) FROM commerce_sales_documents WHERE tenant_id=$1 AND kind='quotation' AND facts->>'reference'='Q-1001'",
                &[&TENANT],
            )
            .await?
            .get(0))
    };

    // A refusal the person can correct is an answer, and writes nothing.
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(client, manager.mutation_context("walkthrough.handoff"))
        .await?;
    let answer: Value = ports
        .write(&mut tx, manager, PORT, &request(customer, "2000-01-01"))
        .await
        .map_err(refusal)?;
    check(
        answer["refused"][0]["field"] == "valid_until" && answer.get("quotation").is_none(),
        "a past validity date is answered as a refusal on valid_until",
    )?;
    tx.commit().await?;
    check(count().await? == 0, "a refused request wrote no quotation")?;

    // A person without commerce.sales.manage is refused by Commerce itself,
    // and the caller's write can no longer commit.
    for named in [customer, i64::MAX] {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(client, outsider.mutation_context("walkthrough.handoff"))
            .await?;
        let refused = ports
            .write::<_, Value>(&mut tx, outsider, PORT, &request(named, "2999-12-31"))
            .await;
        check(
            matches!(refused, Err(PortError::Refused(Error::Forbidden))),
            "a caller without Commerce's capability is refused before any customer feedback",
        )?;
        check(
            tx.commit().await.is_err(),
            "the caller's write cannot commit after the port refused",
        )?;
    }

    // The fixture company is a customer only once a current customer
    // relationship points at it. That is what Core Company treats as not an
    // issuing company.
    {
        let client = db.get().await?;
        client
            .execute(
                "INSERT INTO company_relationships (tenant_id, source_organisation_id, target_organisation_id, role_id) \
                 SELECT $1, $2, $3, id FROM company_relationship_roles WHERE tenant_id=$1 AND code='customer'",
                &[&TENANT, &COMPANY, &customer],
            )
            .await?;
    }
    db.release();

    // The customer is visible, and this caller can sell, so the refusal names
    // the mistake. An id this caller cannot read stays an access error.
    let mut wrong_company = request(customer, "2999-12-31");
    wrong_company["company_id"] = json!(customer);
    let mut tx = boundary
        .begin(
            db.get_mut().await?,
            manager.mutation_context("walkthrough.handoff"),
        )
        .await?;
    let answer: Value = ports
        .write(&mut tx, manager, PORT, &wrong_company)
        .await
        .map_err(refusal)?;
    check(
        answer["refused"][0]["field"] == "company_id"
            && answer["refused"][0]["message"]
                .as_str()
                .unwrap_or("")
                .contains("issuing company"),
        &format!(
            "a customer company used as company_id is refused as the issuing company, got {answer}"
        ),
    )?;
    tx.commit().await?;
    check(
        count().await? == 0,
        "the issuing-company refusal wrote nothing",
    )?;

    let mut unseen = request(customer, "2999-12-31");
    unseen["company_id"] = json!(i64::MAX);
    let mut tx = boundary
        .begin(
            db.get_mut().await?,
            manager.mutation_context("walkthrough.handoff"),
        )
        .await?;
    let unseen_answer = ports
        .write::<_, Value>(&mut tx, manager, PORT, &unseen)
        .await;
    check(
        unseen_answer.is_err(),
        "a company id the caller cannot read is not described as a customer company",
    )?;
    check(
        tx.commit().await.is_err(),
        "that access refusal ends the caller's write",
    )?;

    let mut outsider_customer = request(customer, "2999-12-31");
    outsider_customer["company_id"] = json!(customer);
    let mut tx = boundary
        .begin(
            db.get_mut().await?,
            outsider.mutation_context("walkthrough.handoff"),
        )
        .await?;
    let outsider_answer = ports
        .write::<_, Value>(&mut tx, outsider, PORT, &outsider_customer)
        .await;
    check(
        matches!(outsider_answer, Err(PortError::Refused(Error::Forbidden))),
        "a caller without Commerce access still gets no customer-company explanation",
    )?;
    check(
        tx.commit().await.is_err(),
        "that caller's write cannot commit",
    )?;

    let mut bad_tax = request(customer, "2999-12-31");
    bad_tax["lines"][0]["tax_code"] = json!("NONE");
    bad_tax["lines"][0]["tax_rate"] = json!("6");
    let mut tx = boundary
        .begin(
            db.get_mut().await?,
            manager.mutation_context("walkthrough.handoff"),
        )
        .await?;
    let answer: Value = ports
        .write(&mut tx, manager, PORT, &bad_tax)
        .await
        .map_err(refusal)?;
    check(
        answer["refused"][0]["field"] == "tax_code",
        "NONE with a tax rate above zero is refused on tax_code",
    )?;
    tx.commit().await?;
    check(count().await? == 0, "the tax-code refusal wrote nothing")?;

    // The quotation is written on the caller's write: rolled back with it...
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(client, manager.mutation_context("walkthrough.handoff"))
        .await?;
    let answer: Value = ports
        .write(&mut tx, manager, PORT, &request(customer, "2999-12-31"))
        .await
        .map_err(refusal)?;
    check(
        answer["quotation"]["status"] == "draft",
        "the port answers the draft quotation",
    )?;
    tx.rollback().await?;
    check(
        count().await? == 0,
        "the quotation rolled back with the caller's write",
    )?;

    // ...and committed with it, audited as the caller's own person.
    let client = db.get_mut().await?;
    let mut tx = boundary
        .begin(client, manager.mutation_context("walkthrough.handoff"))
        .await?;
    let answer: Value = ports
        .write(&mut tx, manager, PORT, &request(customer, "2999-12-31"))
        .await
        .map_err(refusal)?;
    tx.commit().await?;
    let quotation = &answer["quotation"];
    let id = quotation["id"].as_i64().ok_or(Error::Invalid)?;
    check(
        quotation["subtotal"] == "59.97"
            && quotation["tax_total"] == "4.80"
            && quotation["total"] == "64.77"
            && quotation["currency_code"] == "MYR",
        "the answer carries Commerce's own totals (59.97 + 8 % tax 4.80 = 64.77)",
    )?;
    let row = checking
        .query_one(
            "SELECT status, facts->>'customer_code', facts->>'reference' FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind='quotation'",
            &[&TENANT, &COMPANY, &id],
        )
        .await?;
    check(
        row.get::<_, String>(0) == "draft"
            && row.get::<_, String>(1) == "company_002"
            && row.get::<_, String>(2) == "Q-1001",
        "the draft quotation is stored for the customer, with the caller's reference",
    )?;
    let audited: i64 = checking
        .query_one(
            "SELECT count(*) FROM base_audit_mutations WHERE tenant_id=$1 AND auditable_type='commerce.sales.quotation' AND auditable_id=$2 AND actor_type='user' AND actor_id=$3",
            &[&TENANT, &id.to_string(), &manager.user()],
        )
        .await?
        .get(0);
    check(
        audited == 1,
        "the quotation is audited once, as the caller's own person",
    )?;
    db.release();
    Ok(())
}
