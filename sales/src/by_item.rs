//! Net order intake, shared by Sales orders and AI Connect.
use crate::VIEW;
use bilibi_database::{Error, Result};
use bilibi_tenancy::{ReadClient, Scope};
use jiff::{civil::Date, ToSpan};
use serde::Serialize;
use serde_json::Value;

#[derive(Serialize)]
pub(crate) struct Report {
    pub company_id: i64,
    pub dates: Vec<String>,
    pub monthly: bool,
    pub page: i64,
    pub has_more: bool,
    pub items: Vec<Item>,
}

#[derive(Serialize)]
pub(crate) struct Item {
    pub product_id: Option<i64>,
    pub product_code: Option<String>,
    pub description: String,
    pub unit: String,
    pub currency_code: String,
    pub quantity: String,
    pub sales: String,
    pub periods: Value,
}

pub(crate) async fn read(
    client: &dyn ReadClient,
    scope: &Scope,
    company: i64,
    end: Option<Date>,
    monthly: bool,
    page: i64,
) -> Result<Report> {
    bilibi_company::authorize_work_target(client, scope, company, VIEW).await?;
    let company_id = bilibi_party_ids::OrganisationId::new(company).map_err(|_| Error::Invalid)?;
    let end = match end {
        Some(date) => date,
        None => bilibi_datetime::company_today(client, scope, Some(company_id)).await?,
    };
    let start = if monthly {
        Date::new(end.year(), 1, 1)
    } else {
        end.checked_sub(6.days())
    }
    .map_err(|_| Error::Invalid)?;
    let mut dates = Vec::new();
    let mut next = start;
    for _ in 0..if monthly { 12 } else { 7 } {
        dates.push(next.to_string());
        next = next
            .checked_add(if monthly { 1.month() } else { 1.day() })
            .map_err(|_| Error::Invalid)?;
    }
    let offset = (page - 1) * 50;
    let rows = client
        .query(
            include_str!("by_item.sql"),
            &[
                &scope.tenant(),
                &company,
                &start.to_string(),
                &next.to_string(),
                &monthly,
                &offset,
            ],
        )
        .await?;
    let items = rows
        .iter()
        .take(50)
        .map(|row| {
            Ok(Item {
                product_id: row.try_get("product_id")?,
                product_code: row.try_get("product_code")?,
                description: row.try_get("description")?,
                unit: row.try_get("unit")?,
                currency_code: row.try_get("currency")?,
                quantity: row.try_get("quantity")?,
                sales: row.try_get("sales")?,
                periods: row.try_get("periods")?,
            })
        })
        .collect::<Result<_>>()?;
    Ok(Report {
        company_id: company,
        dates,
        monthly,
        page,
        has_more: rows.len() > 50,
        items,
    })
}

pub(crate) fn parse_date(raw: &str) -> Option<Date> {
    raw.parse::<Date>()
        .ok()
        .filter(|date| (2..=9998).contains(&date.year()) && date.to_string() == raw)
}
