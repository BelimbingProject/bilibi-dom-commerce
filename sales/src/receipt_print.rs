//! 80 mm counter receipt PDF renderer and private download route
//! (`/commerce/sales-orders/{id}/receipt.pdf`) backed by `bilibi_templates`
//! and `bilibi_artifacts`.
use crate::{
    counter_settings::DEFAULT_WALK_IN_CODE,
    counter_tenders::method_label,
    prepare::text,
    receipt_layout::{CONTRACT, KEY},
    Record, Sales, VIEW,
};
use bilibi_address::{billing_address, CalendarDate, PartyId as AddressPartyId};
use bilibi_artifacts::{Artifacts, InlineDocument, Operation, Owner, PdfOptions, Reference};
use bilibi_branding::Branding;
use bilibi_currency::Currencies;
use bilibi_database::{Db, Error, Result};
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_settings::{Settings, Target};
use bilibi_templates::{CompiledPrint, Origin, PrintFacts, PrintValue, Templates};
use bilibi_tenancy::{PartyProofs, ProofFuture, ReadClient, Scope};
use bilibi_ui::download::{Download, DownloadFuture, DownloadRequest, FileBody};
use jiff::civil::Date;
use rust_decimal::Decimal;
use std::{str::FromStr, sync::Arc};

pub(crate) const SERVICE: &str = "commerce/sales.counter-receipt-print";

pub(crate) struct ReceiptPrint {
    sales: Arc<Sales>,
    artifacts: Arc<Artifacts>,
    templates: Arc<Templates>,
    branding: Arc<Branding>,
    settings: Arc<Settings>,
    parties: Arc<PartyProofs>,
    currencies: Arc<Currencies>,
}

impl ReceiptPrint {
    pub fn new(
        sales: Arc<Sales>,
        artifacts: Arc<Artifacts>,
        templates: Arc<Templates>,
        branding: Arc<Branding>,
        settings: Arc<Settings>,
        parties: Arc<PartyProofs>,
        currencies: Arc<Currencies>,
    ) -> Self {
        Self {
            sales,
            artifacts,
            templates,
            branding,
            settings,
            parties,
            currencies,
        }
    }

    async fn render_inline(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: OrganisationId,
        record: &Record,
    ) -> Result<(InlineDocument, String, String)> {
        let client = db.get().await?;
        let language = self
            .settings
            .get(
                &**client,
                scope,
                Target::Company(company),
                bilibi_templates::LANGUAGE,
            )
            .await?;
        let selected = self
            .templates
            .resolve_print(
                &**client,
                scope,
                KEY,
                Some(company),
                language.value.as_str().unwrap_or("en"),
                None,
            )
            .await?;
        let compiled = CONTRACT
            .compile(&selected.language, &selected.layout)
            .map_err(|_| Error::Invalid)?;
        let malay = selected.language.split('-').next() == Some("ms");
        let accent = self.branding.accent(&**client).await?;
        let issuer = load_issuer_block(client, scope, company.get(), record, malay).await?;
        let customer = load_customer_label(client, scope, &self.parties, record).await;
        let places = self
            .currencies
            .get(&**client, scope, text(&record.facts, "currency_code"))
            .await?
            .map_or(0, |currency| currency.minor_units);
        let inline = build_document(
            &compiled,
            record,
            &issuer,
            customer.as_deref(),
            malay,
            accent,
            places,
        )?;
        let origin_version = match selected.origin {
            Origin::Packaged { version } => format!("packaged-{version}"),
            Origin::Company { revision, .. } | Origin::Tenant { revision } => {
                format!("revision-{revision}")
            }
        };
        let template_version = format!("{}-{origin_version}", selected.language);
        let data_version = format!(
            "{}-rev-{}-{:016x}",
            CONTRACT.version,
            record.revision,
            fnv1a64(inline.html().as_bytes())
        );
        Ok((inline, template_version, data_version))
    }

    pub(crate) async fn render_pdf(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: OrganisationId,
        id: i64,
    ) -> Result<(Vec<u8>, String)> {
        let record = self
            .sales
            .get(db, scope, company.get(), "order", id)
            .await?;
        if record.facts.get("counter_sale") != Some(&serde_json::Value::Bool(true)) {
            return Err(Error::NotFound);
        }
        let (inline, template_version, data_version) =
            self.render_inline(db, scope, company, &record).await?;
        let options = PdfOptions::default()
            .template_version(template_version)
            .data_version(data_version);
        let documents = self.artifacts.for_owner(scope, company, self);
        let metadata = documents
            .render_inline_document(
                db,
                Reference {
                    subject: id.to_string(),
                    kind: "counter-receipt".into(),
                },
                inline,
                &options,
            )
            .await
            .map_err(|_| Error::Internal)?;
        let file = documents
            .read(db, &metadata.document.id)
            .await
            .map_err(|_| Error::Internal)?;
        Ok((file.bytes, format!("receipt-{}.pdf", record.code)))
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    hash
}

fn parse_ref_id(reference: Option<&Reference>) -> Result<i64> {
    reference
        .filter(|r| r.kind == "counter-receipt")
        .and_then(|r| r.subject.parse().ok())
        .filter(|id| *id > 0)
        .ok_or(Error::NotFound)
}

impl Owner for ReceiptPrint {
    fn owner_id(&self) -> &'static str {
        "commerce/sales"
    }
    fn authorize<'a>(
        &'a self,
        c: &'a dyn ReadClient,
        s: &'a Scope,
        company: OrganisationId,
        operation: Operation,
        reference: Option<&'a Reference>,
    ) -> ProofFuture<'a, ()> {
        Box::pin(async move {
            if !matches!(operation, Operation::Create | Operation::Read) {
                return Err(Error::Forbidden);
            }
            bilibi_company::authorize_work_target(c, s, company.get(), VIEW).await?;
            let id = parse_ref_id(reference)?;
            c.query_opt(
                "SELECT id FROM commerce_sales_documents \
                 WHERE tenant_id=$1 AND company_id=$2 AND kind='order' AND id=$3 \
                   AND (facts->>'counter_sale')::boolean IS TRUE",
                &[&s.tenant(), &company.get(), &id],
            )
            .await?
            .ok_or(Error::NotFound)?;
            Ok(())
        })
    }
}

fn format_address_lines(address: &bilibi_address::AddressInput) -> Vec<String> {
    let mut lines: Vec<String> = [&address.line1, &address.line2, &address.line3]
        .into_iter()
        .flatten()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect();
    let place = [
        &address.postcode,
        &address.locality,
        &address.admin1_code,
        &address.country_iso,
    ]
    .into_iter()
    .flatten()
    .map(|s| s.trim())
    .filter(|s| !s.is_empty())
    .collect::<Vec<_>>()
    .join(" ");
    if !place.is_empty() {
        lines.push(place);
    }
    lines
}

async fn as_of_date(
    client: &tokio_postgres::Client,
    scope: &Scope,
    record: &Record,
) -> Result<CalendarDate> {
    let raw = text(&record.facts, "price_on");
    let chosen = if raw.len() == 10 && Date::from_str(raw).is_ok() {
        raw.to_owned()
    } else {
        crate::prepare::today(client, scope, record.company_id).await?
    };
    CalendarDate::try_from(chosen).map_err(|_| Error::Internal)
}

async fn load_issuer_block(
    client: &tokio_postgres::Client,
    scope: &Scope,
    company_id: i64,
    record: &Record,
    malay: bool,
) -> Result<String> {
    let identity = bilibi_company::identity(client, scope, company_id)
        .await?
        .ok_or(Error::NotFound)?;
    let mut lines = vec![identity.display_name];
    let reg_label = if malay {
        "No. pendaftaran"
    } else {
        "Registration no."
    };
    let tax_label = if malay { "No. cukai" } else { "Tax ID" };
    let phone_label = if malay { "Telefon" } else { "Phone" };
    match bilibi_company::detail(client, scope, company_id).await {
        Ok((company, masked)) => {
            if !masked.contains("registration_number") {
                if let Some(reg) = company
                    .registration_number
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    lines.push(format!("{reg_label}: {reg}"));
                }
            }
            if !masked.contains("tax_id") && !company.tax_id.trim().is_empty() {
                lines.push(format!("{tax_label}: {}", company.tax_id.trim()));
            }
            if !masked.contains("phone") && !company.phone.trim().is_empty() {
                lines.push(format!("{phone_label}: {}", company.phone.trim()));
            }
        }
        Err(Error::Forbidden) => {}
        Err(err) => return Err(err),
    }
    if let (Ok(org_id), Ok(date)) = (
        bilibi_address::OrganisationId::new(company_id),
        as_of_date(client, scope, record).await,
    ) {
        if let Ok(Some(attached)) =
            billing_address(client, scope, AddressPartyId::Organisation(org_id), &date).await
        {
            lines.extend(format_address_lines(&attached.address.address));
        }
    }
    Ok(lines.join("\n"))
}

async fn load_customer_label(
    client: &tokio_postgres::Client,
    scope: &Scope,
    parties: &PartyProofs,
    record: &Record,
) -> Option<String> {
    let customer_code = text(&record.facts, "customer_code");
    if customer_code.eq_ignore_ascii_case(DEFAULT_WALK_IN_CODE) {
        return None;
    }
    let customer_kind = text(&record.facts, "customer_kind");
    let customer_id = record.facts["customer_id"].as_i64().filter(|id| *id > 0);
    if let Some(id) = customer_id {
        let party = match customer_kind {
            "company" => OrganisationId::new(id).ok().map(PartyId::Organisation),
            "person" => PersonId::new(id).ok().map(PartyId::Person),
            _ => None,
        };
        if let Some(party) = party {
            if let Ok(identity) = parties.party_identity(client, scope, party).await {
                if !identity.name.trim().is_empty() {
                    return Some(identity.name);
                }
            }
        }
    }
    let stored = text(&record.facts, "customer_name");
    if !stored.is_empty() {
        Some(stored.to_owned())
    } else if !customer_code.is_empty() {
        Some(customer_code.to_owned())
    } else {
        None
    }
}

fn build_document(
    compiled: &CompiledPrint<'_>,
    record: &Record,
    issuer: &str,
    customer: Option<&str>,
    malay: bool,
    accent: bilibi_ui::Accent,
    places: u32,
) -> Result<InlineDocument> {
    let facts = &record.facts;
    let state = if record.undone_return_id.is_some() {
        "undone"
    } else {
        "confirmed"
    };
    let has_tenders = facts["tenders"]
        .as_array()
        .is_some_and(|rows| !rows.is_empty());
    let status_text = if let Some(ref ret_num) = record.undone_return_number {
        if malay {
            format!("Dibatalkan (Pulangan #{ret_num})")
        } else {
            format!("Undone (Return #{ret_num})")
        }
    } else if record.undone_return_id.is_some() {
        if malay {
            "Dibatalkan".into()
        } else {
            "Undone".into()
        }
    } else if has_tenders {
        if malay {
            "Dibayar".into()
        } else {
            "Paid".into()
        }
    } else if malay {
        "Direkodkan".into()
    } else {
        "Posted".into()
    };

    let currency = text(facts, "currency_code");
    let price_on = Date::from_str(text(facts, "price_on")).map_err(|_| Error::Invalid)?;
    let subtotal = Decimal::from_str(text(facts, "subtotal")).map_err(|_| Error::Invalid)?;
    let tax_total = Decimal::from_str(text(facts, "tax_total")).map_err(|_| Error::Invalid)?;
    let total = Decimal::from_str(text(facts, "total")).map_err(|_| Error::Invalid)?;

    let raw_lines = facts["lines"].as_array().ok_or(Error::Invalid)?;
    let mut line_rows = Vec::with_capacity(raw_lines.len());
    for line in raw_lines {
        let qty = Decimal::from_str(text(line, "quantity")).map_err(|_| Error::Invalid)?;
        let unit_price = Decimal::from_str(text(line, "unit_price")).map_err(|_| Error::Invalid)?;
        let line_total = Decimal::from_str(text(line, "total")).map_err(|_| Error::Invalid)?;
        line_rows.push(vec![
            ("description", PrintValue::Text(text(line, "description"))),
            ("quantity", PrintValue::Decimal(qty.normalize())),
            (
                "unit_price",
                PrintValue::Money {
                    amount: unit_price,
                    currency,
                    places,
                },
            ),
            (
                "total",
                PrintValue::Money {
                    amount: line_total,
                    currency,
                    places,
                },
            ),
        ]);
    }
    let line_slices: Vec<PrintFacts<'_>> = line_rows.iter().map(Vec::as_slice).collect();

    let raw_tenders = facts["tenders"].as_array();
    let mut tender_labels: Vec<String> = Vec::new();
    if let Some(tenders) = raw_tenders {
        for t in tenders {
            let base = method_label(text(t, "method"), malay);
            let reference = text(t, "reference");
            if reference.is_empty() {
                tender_labels.push(base.to_owned());
            } else {
                tender_labels.push(format!("{base} ({reference})"));
            }
        }
    }
    let mut tender_rows = Vec::new();
    if let Some(tenders) = raw_tenders {
        for (idx, t) in tenders.iter().enumerate() {
            let tendered =
                Decimal::from_str(text(t, "tendered_amount")).map_err(|_| Error::Invalid)?;
            let applied = Decimal::from_str(text(t, "amount")).map_err(|_| Error::Invalid)?;
            tender_rows.push(vec![
                ("method", PrintValue::Text(&tender_labels[idx])),
                (
                    "tendered",
                    PrintValue::Money {
                        amount: tendered,
                        currency,
                        places,
                    },
                ),
                (
                    "applied",
                    PrintValue::Money {
                        amount: applied,
                        currency,
                        places,
                    },
                ),
            ]);
        }
    }
    let tender_slices: Vec<PrintFacts<'_>> = tender_rows.iter().map(Vec::as_slice).collect();

    let number = format!("#{}", record.code);
    let mut values = vec![
        ("issuer", PrintValue::Text(issuer)),
        ("number", PrintValue::Text(&number)),
        ("price_on", PrintValue::Date(price_on)),
        ("status", PrintValue::Text(&status_text)),
        ("lines", PrintValue::Rows(&line_slices)),
        (
            "subtotal",
            PrintValue::Money {
                amount: subtotal,
                currency,
                places,
            },
        ),
        (
            "tax_total",
            PrintValue::Money {
                amount: tax_total,
                currency,
                places,
            },
        ),
        (
            "total",
            PrintValue::Money {
                amount: total,
                currency,
                places,
            },
        ),
    ];
    if let Some(cust) = customer.filter(|s| !s.is_empty()) {
        values.push(("customer", PrintValue::Text(cust)));
    }
    let default_ref = format!("Counter sale {}", text(facts, "price_on"));
    let reference = text(facts, "reference");
    if !reference.is_empty() && reference != default_ref {
        values.push(("reference", PrintValue::Text(reference)));
    }
    if !tender_slices.is_empty() {
        values.push(("tenders", PrintValue::Rows(&tender_slices)));
    }
    if let Ok(change) = Decimal::from_str(text(facts, "change_due")) {
        if change > Decimal::ZERO {
            values.push((
                "change_due",
                PrintValue::Money {
                    amount: change,
                    currency,
                    places,
                },
            ));
        }
    }
    compiled
        .document(state, &values, accent)
        .map_err(|_| Error::Invalid)
}

impl Download<Scope, Error> for ReceiptPrint {
    fn serve<'a>(&'a self, r: DownloadRequest<'a, Scope>) -> DownloadFuture<'a, Error> {
        Box::pin(async move {
            let id = r
                .path
                .get("id")
                .and_then(|id| id.parse::<i64>().ok())
                .filter(|id| *id > 0)
                .ok_or(Error::NotFound)?;
            let company_id = {
                let client = r.db.get().await?;
                let allowed: Vec<i64> = crate::companies::allowed(&**client, r.scope, VIEW)
                    .await?
                    .into_iter()
                    .map(|c| c.id)
                    .collect();
                crate::companies::document_company(
                    &**client,
                    r.scope.tenant(),
                    "order",
                    id,
                    &allowed,
                )
                .await?
                .ok_or(Error::NotFound)?
            };
            let company = OrganisationId::new(company_id).map_err(|_| Error::NotFound)?;
            let (bytes, filename) = self.render_pdf(r.db, r.scope, company, id).await?;
            Ok(FileBody::inline(bytes, "application/pdf", &filename))
        })
    }
}
