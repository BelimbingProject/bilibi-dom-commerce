//! References use the same company reach and view capability as Sales pages.
use crate::VIEW;
use bilibi_database::Error;
use bilibi_grid::{Field, FieldType, GridContribution, Source, TableDecl};
use bilibi_records::{Access, RecordKind, RecordOwner};
use bilibi_tenancy::{ProofClient, ProofFuture, Scope};

struct Owner(&'static str);
static DELIVERY: Owner = Owner("delivery");
static QUOTATION: Owner = Owner("quotation");
static ORDER: Owner = Owner("order");
static RETURN: Owner = Owner("return");
impl RecordOwner for Owner {
    fn authorize<'a>(
        &'a self,
        client: &'a dyn ProofClient,
        scope: &'a Scope,
        id: &'a str,
    ) -> ProofFuture<'a, Access> {
        Box::pin(async move {
            let Some(id) = id.parse::<i64>().ok().filter(|id| *id > 0) else {
                return Ok(Access::NotFound);
            };
            let row = client
                .query_opt(
                    "SELECT company_id FROM commerce_sales_documents WHERE tenant_id=$1 AND id=$2 AND kind=$3",
                    &[&scope.tenant(), &id, &self.0],
                )
                .await?;
            let Some(row) = row else {
                return Ok(Access::NotFound);
            };
            match bilibi_company::authorize_work_target(
                client,
                scope,
                row.try_get("company_id")?,
                VIEW,
            )
            .await
            {
                Ok(_) => Ok(Access::Readable),
                Err(Error::NotFound) => Ok(Access::NotFound),
                Err(Error::Forbidden) => Ok(Access::Forbidden),
                Err(error) => Err(error),
            }
        })
    }
}
pub(crate) const DELIVERY_KIND: &str = "commerce.sales.delivery";
pub(crate) const QUOTATION_KIND: &str = "commerce.sales.quotation";
pub(crate) const ORDER_KIND: &str = "commerce.sales.order";
pub(crate) const RETURN_KIND: &str = "commerce.sales.return";

bilibi_records::declare!(
    "commerce/sales",
    RecordKind::new(DELIVERY_KIND, "commerce_sales_deliveries", &DELIVERY)
        .page("/commerce/delivery-orders/{id}")
);
bilibi_records::declare!(
    "commerce/sales",
    RecordKind::new(QUOTATION_KIND, "commerce_sales_quotations", &QUOTATION)
        .page("/commerce/quotations/{id}")
);
bilibi_records::declare!(
    "commerce/sales",
    RecordKind::new(ORDER_KIND, "commerce_sales_orders", &ORDER)
        .page("/commerce/sales-orders/{id}")
);
bilibi_records::declare!(
    "commerce/sales",
    RecordKind::new(RETURN_KIND, "commerce_sales_returns", &RETURN)
        .page("/commerce/sales-returns/{id}")
);

const DOC_FIELDS: &[Field] = &[
    Field::new("id", "ID", FieldType::Integer),
    Field::new("code", "Number or code", FieldType::String),
    Field::new("custom_fields", "Custom fields", FieldType::String).hidden(),
];
const PLAIN_FIELDS: &[Field] = &[
    Field::new("id", "ID", FieldType::Integer),
    Field::new("code", "Number or code", FieldType::String),
];

static GRID: GridContribution = GridContribution {
    tables: &[
        TableDecl::new(
            "commerce_sales_quotations",
            "Quotations",
            VIEW,
            Source::tenant("SELECT id, number::text AS code, custom_fields FROM commerce_sales_documents WHERE tenant_id=$1 AND kind='quotation' AND ($2::bigint=0 OR company_id IN (SELECT d.company_id FROM user_desks d JOIN users u ON u.tenant_id=d.tenant_id AND u.person_id=d.person_id AND u.kind='staff' AND u.deleted_at IS NULL WHERE d.tenant_id=$1 AND u.id=$2))"),
            "id",
            DOC_FIELDS,
        )
        .label_field("code")
        .record_types(&["commerce.sales.quotation"]),
        TableDecl::new(
            "commerce_sales_orders",
            "Sales orders",
            VIEW,
            Source::tenant("SELECT id, number::text AS code, custom_fields FROM commerce_sales_documents WHERE tenant_id=$1 AND kind='order' AND ($2::bigint=0 OR company_id IN (SELECT d.company_id FROM user_desks d JOIN users u ON u.tenant_id=d.tenant_id AND u.person_id=d.person_id AND u.kind='staff' AND u.deleted_at IS NULL WHERE d.tenant_id=$1 AND u.id=$2))"),
            "id",
            DOC_FIELDS,
        )
        .label_field("code")
        .record_types(&["commerce.sales.order"]),
        TableDecl::new(
            "commerce_sales_deliveries",
            "Delivery orders",
            VIEW,
            Source::tenant("SELECT id, number::text AS code FROM commerce_sales_documents WHERE tenant_id=$1 AND kind='delivery' AND ($2::bigint=0 OR company_id IN (SELECT d.company_id FROM user_desks d JOIN users u ON u.tenant_id=d.tenant_id AND u.person_id=d.person_id AND u.kind='staff' AND u.deleted_at IS NULL WHERE d.tenant_id=$1 AND u.id=$2))"),
            "id",
            PLAIN_FIELDS,
        )
        .label_field("code")
        .record_types(&["commerce.sales.delivery"]),
        TableDecl::new(
            "commerce_sales_returns",
            "Sales returns",
            VIEW,
            Source::tenant("SELECT id, number::text AS code FROM commerce_sales_documents WHERE tenant_id=$1 AND kind='return' AND ($2::bigint=0 OR company_id IN (SELECT d.company_id FROM user_desks d JOIN users u ON u.tenant_id=d.tenant_id AND u.person_id=d.person_id AND u.kind='staff' AND u.deleted_at IS NULL WHERE d.tenant_id=$1 AND u.id=$2))"),
            "id",
            PLAIN_FIELDS,
        )
        .label_field("code")
        .record_types(&["commerce.sales.return"]),
    ],
    record_fields: &[],
    links: &[],
};
bilibi_grid::contribute!("commerce/sales", "commerce/sales.records", &GRID);
