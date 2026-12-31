//! Quotation PDF download and shared PDF renderer backed by `bilibi_templates`
//! and `bilibi_artifacts`. Used by both `/commerce/quotations/{id}/pdf` and
//! `commerce.sales.quotation.send_email`.
use crate::{
    prepare::text,
    quotation_layout::{CONTRACT, KEY},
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

pub(crate) const SERVICE: &str = "commerce/sales.quotation-print";
pub(crate) const RENDERER_SERVICE: &str = "commerce/sales.quotation-renderer";

/// Rendered quotation PDF bytes and download/attachment filename.
pub struct RenderedPdf {
    pub bytes: Vec<u8>,
    pub filename: String,
}

pub(crate) struct QuotationPrint {
    sales: Arc<Sales>,
    artifacts: Arc<Artifacts>,
    templates: Arc<Templates>,
    branding: Arc<Branding>,
    settings: Arc<Settings>,
    parties: Arc<PartyProofs>,
    currencies: Arc<Currencies>,
}

impl QuotationPrint {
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

    /// Build the compiled HTML document for a quotation without invoking Chromium.
    pub(crate) async fn render_inline(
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
        let customer = load_customer_block(client, scope, &self.parties, record).await?;
        // A code the list does not hold prints its figures as stored.
        let places = self
            .currencies
            .get(&**client, scope, text(&record.facts, "currency_code"))
            .await?
            .map_or(0, |currency| currency.minor_units);
        let inline = build_document(&compiled, record, &issuer, &customer, malay, accent, places)?;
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

    /// Render (or read cached) quotation PDF bytes through `bilibi_artifacts`.
    pub(crate) async fn render_pdf(
        &self,
        db: &mut Db,
        scope: &Scope,
        company: OrganisationId,
        id: i64,
    ) -> Result<RenderedPdf> {
        let record = self
            .sales
            .get(db, scope, company.get(), "quotation", id)
            .await?;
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
                    kind: "quotation".into(),
                },
                inline,
                &options,
            )
            .await
            .map_err(bilibi_artifacts::Error::into_print_error)?;
        let file = documents
            .read(db, &metadata.document.id)
            .await
            .map_err(bilibi_artifacts::Error::into_print_error)?;
        Ok(RenderedPdf {
            bytes: file.bytes,
            filename: format!("quotation-{}.pdf", record.code),
        })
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
        .filter(|r| r.kind == "quotation")
        .and_then(|r| r.subject.parse().ok())
        .filter(|id| *id > 0)
        .ok_or(Error::NotFound)
}

impl Owner for QuotationPrint {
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
                "SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='quotation' AND id=$3",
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
            if !masked.contains("email") && !company.email.trim().is_empty() {
                lines.push(format!("Email: {}", company.email.trim()));
            }
            if !masked.contains("phone") && !company.phone.trim().is_empty() {
                lines.push(format!("{phone_label}: {}", company.phone.trim()));
            }
        }
        Err(Error::Forbidden) => {}
        Err(err) => return Err(err),
    }
    if let Ok(org_id) = bilibi_address::OrganisationId::new(company_id) {
        if let Ok(date) = as_of_date(client, scope, record).await {
            if let Ok(Some(attached)) =
                billing_address(client, scope, AddressPartyId::Organisation(org_id), &date).await
            {
                lines.extend(format_address_lines(&attached.address.address));
            }
        }
    }
    Ok(lines.join("\n"))
}

async fn load_customer_block(
    client: &tokio_postgres::Client,
    scope: &Scope,
    parties: &PartyProofs,
    record: &Record,
) -> Result<String> {
    let customer_kind = text(&record.facts, "customer_kind");
    let customer_code = text(&record.facts, "customer_code");
    let customer_id = record.facts["customer_id"].as_i64().filter(|id| *id > 0);
    let mut name = customer_code.to_owned();
    if let Some(id) = customer_id {
        let party = match customer_kind {
            "company" => OrganisationId::new(id).ok().map(PartyId::Organisation),
            "person" => PersonId::new(id).ok().map(PartyId::Person),
            _ => None,
        };
        if let Some(party) = party {
            if let Ok(identity) = parties.party_identity(client, scope, party).await {
                if !identity.name.trim().is_empty() {
                    name = identity.name;
                }
            }
        }
    }
    let mut lines = vec![name];
    if let (Some(id), Ok(date)) = (customer_id, as_of_date(client, scope, record).await) {
        let addr_owner = match customer_kind {
            "company" => bilibi_address::OrganisationId::new(id)
                .ok()
                .map(AddressPartyId::Organisation),
            "person" => bilibi_address::PersonId::new(id)
                .ok()
                .map(AddressPartyId::Person),
            _ => None,
        };
        if let Some(owner) = addr_owner {
            if let Ok(Some(attached)) = billing_address(client, scope, owner, &date).await {
                lines.extend(format_address_lines(&attached.address.address));
            }
        }
    }
    Ok(lines.join("\n"))
}

fn format_term(code: &str, description: &str) -> String {
    match (code.trim(), description.trim()) {
        ("", "") => String::new(),
        (c, "") => c.to_owned(),
        ("", d) => d.to_owned(),
        (c, d) => format!("{c} — {d}"),
    }
}

fn build_document(
    compiled: &CompiledPrint<'_>,
    record: &Record,
    issuer: &str,
    customer: &str,
    malay: bool,
    accent: bilibi_ui::Accent,
    places: u32,
) -> Result<InlineDocument> {
    let facts = &record.facts;
    let status = match (malay, record.status.as_str()) {
        (false, "draft") => "Draft",
        (false, "sent") => "Sent",
        (false, "accepted") => "Accepted",
        (false, "rejected") => "Rejected",
        (false, "expired") => "Expired",
        (true, "draft") => "Draf",
        (true, "sent") => "Dihantar",
        (true, "accepted") => "Diterima",
        (true, "rejected") => "Ditolak",
        (true, "expired") => "Tamat tempoh",
        _ => return Err(Error::Invalid),
    };
    let currency = text(facts, "currency_code");
    let price_on = Date::from_str(text(facts, "price_on")).map_err(|_| Error::Invalid)?;
    let valid_until = Date::from_str(text(facts, "valid_until")).map_err(|_| Error::Invalid)?;
    let subtotal = Decimal::from_str(text(facts, "subtotal")).map_err(|_| Error::Invalid)?;
    let tax_total = Decimal::from_str(text(facts, "tax_total")).map_err(|_| Error::Invalid)?;
    let total = Decimal::from_str(text(facts, "total")).map_err(|_| Error::Invalid)?;

    let raw_lines = facts["lines"].as_array().ok_or(Error::Invalid)?;
    let mut tax_rates: Vec<String> = Vec::with_capacity(raw_lines.len());
    for line in raw_lines {
        let rate_str = text(line, "tax_rate");
        let formatted = Decimal::from_str(rate_str)
            .map(|d| format!("{}%", d.normalize()))
            .unwrap_or_default();
        tax_rates.push(formatted);
    }

    let mut rows = Vec::with_capacity(raw_lines.len());
    for (idx, line) in raw_lines.iter().enumerate() {
        let line_no = line["line_number"].as_i64().unwrap_or((idx + 1) as i64);
        let qty = Decimal::from_str(text(line, "quantity")).map_err(|_| Error::Invalid)?;
        let unit_price = Decimal::from_str(text(line, "unit_price")).map_err(|_| Error::Invalid)?;
        let line_tax = Decimal::from_str(text(line, "tax_total")).map_err(|_| Error::Invalid)?;
        let line_total = Decimal::from_str(text(line, "total")).map_err(|_| Error::Invalid)?;
        let mut fields = vec![
            ("line", PrintValue::Integer(line_no)),
            ("description", PrintValue::Text(text(line, "description"))),
            ("quantity", PrintValue::Decimal(qty.normalize())),
            ("unit", PrintValue::Text(text(line, "unit"))),
            (
                "unit_price",
                PrintValue::Money {
                    amount: unit_price,
                    currency,
                    places,
                },
            ),
            (
                "tax_total",
                PrintValue::Money {
                    amount: line_tax,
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
        ];
        let product = text(line, "product_code");
        if !product.is_empty() {
            fields.push(("product", PrintValue::Text(product)));
        }
        let tax_code = text(line, "tax_code");
        if !tax_code.is_empty() {
            fields.push(("tax_code", PrintValue::Text(tax_code)));
        }
        if !tax_rates[idx].is_empty() {
            fields.push(("tax_rate", PrintValue::Text(&tax_rates[idx])));
        }
        rows.push(fields);
    }
    let row_slices: Vec<PrintFacts<'_>> = rows.iter().map(Vec::as_slice).collect();

    let number = format!("Q-{}", record.code);
    let incoterm = format_term(
        text(facts, "incoterm_code"),
        text(facts, "incoterm_description"),
    );
    let payment_term = format_term(
        text(facts, "payment_term_code"),
        text(facts, "payment_term_description"),
    );
    let notes = if malay {
        format!("Harga sebut harga ini sah sehingga {valid_until}.")
    } else {
        format!("Prices on this quotation are valid until {valid_until}.")
    };

    let mut values = vec![
        ("number", PrintValue::Text(&number)),
        ("status", PrintValue::Text(status)),
        ("price_on", PrintValue::Date(price_on)),
        ("valid_until", PrintValue::Date(valid_until)),
        ("issuer", PrintValue::Text(issuer)),
        ("customer", PrintValue::Text(customer)),
        ("lines", PrintValue::Rows(&row_slices)),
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
        ("notes", PrintValue::Text(&notes)),
    ];
    let contact = text(facts, "contact_name");
    if !contact.is_empty() {
        values.push(("contact", PrintValue::Text(contact)));
    }
    let reference = text(facts, "reference");
    if !reference.is_empty() {
        values.push(("reference", PrintValue::Text(reference)));
    }
    if !incoterm.is_empty() {
        values.push(("incoterm", PrintValue::Text(&incoterm)));
    }
    if !payment_term.is_empty() {
        values.push(("payment_term", PrintValue::Text(&payment_term)));
    }
    compiled
        .document(&record.status, &values, accent)
        .map_err(|_| Error::Invalid)
}

pub(crate) struct QuotationDownload {
    renderer: Arc<QuotationPrint>,
}

impl QuotationDownload {
    pub fn new(renderer: Arc<QuotationPrint>) -> Self {
        Self { renderer }
    }
}

impl Download<Scope, Error> for QuotationDownload {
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
                    "quotation",
                    id,
                    &allowed,
                )
                .await?
                .ok_or(Error::NotFound)?
            };
            let company = OrganisationId::new(company_id).map_err(|_| Error::NotFound)?;
            let pdf = self.renderer.render_pdf(r.db, r.scope, company, id).await?;
            Ok(FileBody::inline(
                pdf.bytes,
                "application/pdf",
                &pdf.filename,
            ))
        })
    }
}
