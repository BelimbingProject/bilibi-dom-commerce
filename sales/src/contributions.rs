use crate::{Sales, CONFIRM, MANAGE, MODULE, SERVICE, VIEW};
use bilibi_authz::{CapabilityDefinition as C, RoleDefinition, VocabularyContribution, VOCABULARY};
use bilibi_events::{EventType, Events, EVENTS};
use bilibi_menu::{MenuItem, Requirement};
use bilibi_module_registry::{
    contributions::{
        Access, CompanyScope, Embed, EmbedContext, Method, PageWrites, Pending, Route, Seed,
        SeedAction, SeedMode, EMBEDS, PAGE_WRITES, ROUTES, SEEDS,
    },
    Contribution, Layer, Module, Provenance, Service,
};
use bilibi_tenancy::Scope;
use bilibi_ui::page::PageService;
use std::sync::Arc;
pub(crate) const PAGES: &str = "commerce/sales.pages";
macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}
inventory::submit! {
    Module {
        id: MODULE,
        layer: Layer::Domains,
        dependencies: &[
            "base/watchers",
            "core/activity",
            "base/agent_api",
            "base/artifacts",
            "base/branding",
            "base/custom_fields",
            "base/settings",
            "base/settings_editor",
            "base/templates",
            "base/authz",
            "base/database",
            "base/datetime",
            "base/events",
            "base/grid",
            "base/locale",
            "base/mail",
            "base/menu",
            "base/queue",
            "base/records",
            "base/party_ids",
            "base/principal_directory",
            "base/ports",
            "base/tenancy",
            "base/ui",
            "core/address",
            "core/company",
            "core/currency",
            "core/person",
            "core/product",
        ],
        migrations: &[
            ("commerce-sales-001-sales", include_str!("../migrations/001-sales.sql")),
            ("commerce-sales-002-deliveries", include_str!("../migrations/002-deliveries.sql")),
            ("commerce-sales-003-core-products", include_str!("../migrations/003-core-products.sql")),
            ("commerce-sales-004-com-exp-1", include_str!("../migrations/004-com-exp-1.sql")),
            ("commerce-sales-005-packing-deliveries", include_str!("../migrations/005-packing-deliveries.sql")),
            ("commerce-sales-006-quotation-mail", include_str!("../migrations/006-quotation-mail.sql")),
            ("commerce-sales-007-invoice-link", include_str!("../migrations/007-invoice-link.sql")),
            ("commerce-sales-008-invoice-failure", include_str!("../migrations/008-invoice-failure.sql")),
            ("commerce-sales-009-external-source", include_str!("../migrations/009-external-source.sql")),
            ("commerce-sales-010-retail-counter", include_str!("../migrations/010-retail-counter.sql")),
            ("commerce-sales-011-draft-delivery-lots", include_str!("../migrations/011-draft-delivery-lots.sql")),
            ("commerce-sales-012-invoice-terms", include_str!("../migrations/012-invoice-terms.sql")),
            ("commerce-sales-013-lock-shipped-lots", include_str!("../migrations/013-lock-shipped-lots.sql")),
            ("commerce-sales-014-sales-periods", include_str!("../migrations/014-sales-periods.sql")),
        ],
        services: &[
            Service {
                id: SERVICE,
                factory: |services| {
                    let ports = services.get::<bilibi_ports::Ports>(bilibi_ports::SERVICE)?;
                    crate::operations::bind(
                        services.get::<Events>(bilibi_events::SERVICE)?,
                        services.get(bilibi_records::SERVICE)?,
                        services.get("base/tenancy.parties")?,
                        services.get(bilibi_currency::SERVICE)?,
                        services.get(bilibi_product::SERVICE)?,
                        services.get(bilibi_custom_fields::SERVICE)?,
                        services.get(bilibi_queue::SERVICE)?,
                        services.get(bilibi_templates::SERVICE)?,
                        services.get("base/settings.store")?,
                        ports.clone(),
                    )?;
                    Ok(Arc::new(Sales::new(ports)))
                },
            },
            Service {
                id: crate::print::SERVICE,
                factory: |services| {
                    Ok(Arc::new(bilibi_ui::download::DownloadService::<
                        Scope,
                        bilibi_database::Error,
                    >(Arc::new(crate::print::DeliveryPrint::new(
                        services.get::<Sales>(SERVICE)?,
                        services.get("base/artifacts.store")?,
                        services.get(bilibi_templates::SERVICE)?,
                        services.get(bilibi_branding::SERVICE)?,
                        services.get("base/settings.store")?,
                    )))))
                },
            },
            Service {
                id: crate::quotation_print::RENDERER_SERVICE,
                factory: |services| {
                    Ok(Arc::new(crate::quotation_print::QuotationPrint::new(
                        services.get::<Sales>(SERVICE)?,
                        services.get("base/artifacts.store")?,
                        services.get(bilibi_templates::SERVICE)?,
                        services.get(bilibi_branding::SERVICE)?,
                        services.get("base/settings.store")?,
                        services.get("base/tenancy.parties")?,
                        services.get(bilibi_currency::SERVICE)?,
                    )))
                },
            },
            Service {
                id: crate::quotation_print::SERVICE,
                factory: |services| {
                    Ok(Arc::new(bilibi_ui::download::DownloadService::<
                        Scope,
                        bilibi_database::Error,
                    >(Arc::new(crate::quotation_print::QuotationDownload::new(
                        services.get(crate::quotation_print::RENDERER_SERVICE)?,
                    )))))
                },
            },
            Service {
                id: crate::receipt_print::SERVICE,
                factory: |services| {
                    Ok(Arc::new(bilibi_ui::download::DownloadService::<
                        Scope,
                        bilibi_database::Error,
                    >(Arc::new(crate::receipt_print::ReceiptPrint::new(
                        services.get::<Sales>(SERVICE)?,
                        services.get("base/artifacts.store")?,
                        services.get(bilibi_templates::SERVICE)?,
                        services.get(bilibi_branding::SERVICE)?,
                        services.get("base/settings.store")?,
                        services.get("base/tenancy.parties")?,
                        services.get(bilibi_currency::SERVICE)?,
                    )))))
                },
            },
            Service {
                id: crate::quotation_mail_worker::SERVICE,
                factory: |services| {
                    Ok(Arc::new(bilibi_queue::HandlerService(Arc::new(
                        crate::quotation_mail_worker::SendQuotationEmail {
                            printer: services.get(crate::quotation_print::RENDERER_SERVICE)?,
                            mailer: services.get(bilibi_mail::SERVICE)?,
                        },
                    ))))
                },
            },
            Service {
                id: crate::quotation_mail_worker::ENDING_SERVICE,
                factory: |_| {
                    Ok(Arc::new(bilibi_queue::EndingService(Arc::new(
                        crate::quotation_mail_worker::QuotationMailEnded,
                    ))))
                },
            },
            Service {
                id: crate::packing_subscriber::PACKING_WORKER_SERVICE,
                factory: |services| {
                    Ok(crate::packing_subscriber::worker_service(
                        services.get(bilibi_agent_api::job::SERVICE)?,
                    ))
                },
            },
            Service {
                id: PAGES,
                factory: |services| {
                    Ok(Arc::new(PageService::<Scope, bilibi_database::Error>(
                        Arc::new(
                            crate::web::Pages::new(
                                services.get::<Sales>(SERVICE)?,
                                services.get(bilibi_agent_api::page::SERVICE)?,
                                services.get(bilibi_grid::PAGE_VIEWS)?,
                                services.get("base/datetime.display")?,
                                services.get("base/locale.locales")?,
                                services.get(bilibi_currency::SERVICE)?,
                                services.get(bilibi_product::SERVICE)?,
                                services.get(bilibi_records::SERVICE)?,
                                services.get("base/tenancy.parties")?,
                                services.get(bilibi_custom_fields::SERVICE)?,
                                services.get("base/principal_directory.directory")?,
                            )
                            .with_panels(crate::web::record_panels()?)
                            .with_notifications(
                                services
                                    .get::<bilibi_database::Notifications>(
                                        bilibi_database::NOTIFICATIONS,
                                    )
                                    .ok(),
                            ),
                        ),
                    )))
                },
            },
        ],
    }
}
inventory::submit! {
    Contribution::new(
        SEEDS,
        "commerce/sales.incoterms-2020",
        provenance!(),
        &Seed {
            version: "commerce-sales-incoterms-2020-v1",
            mode: SeedMode::Production,
            action: SeedAction::Sql(include_str!("../seeds/incoterms-2020.sql")),
        },
    )
}
inventory::submit! {
    Contribution::new(
        VOCABULARY,
        "commerce/sales.vocabulary",
        provenance!(),
        &VocabularyContribution {
            domains: &["commerce"],
            verbs: &["confirm", "fail", "reverse"],
            capabilities: &[
                C::tenant(VIEW),
                C::tenant(crate::MARGIN_VIEW).describe("See costs and margins on draft quotations and sales orders."),
                C::tenant(MANAGE),
                C::tenant(CONFIRM).describe("Confirm sales orders and post counter sales."),
                C::tenant(crate::RETURNS_MANAGE).describe("Create, receive and cancel sales returns."),
                C::tenant(crate::COUNTER_REVERSE).describe("Undo a counter sale and reverse its payments. Also requires sales returns access."),
                C::tenant(crate::SETTINGS_MANAGE),
                C::tenant(crate::follow_up::MANAGE),
                C::tenant(crate::quotation_mail_worker::MAIL_FAIL),
            ],
            roles: &[
                RoleDefinition {
                    code: "tenant_owner",
                    name: "Tenant Owner",
                    description: "Contributed system role; reconciled explicitly",
                    grant_all: false,
                    capabilities: &[
                        VIEW,
                        crate::MARGIN_VIEW,
                        MANAGE,
                        CONFIRM,
                        crate::RETURNS_MANAGE,
                        crate::COUNTER_REVERSE,
                        crate::SETTINGS_MANAGE,
                        crate::follow_up::MANAGE,
                    ],
                },
                // Approves reversals and returns. Keep this job out of ORDINARY_JOBS.
                RoleDefinition::job(
                    "sales_supervisor",
                    "Sales supervisor",
                    "Open sales orders, undo counter sales and handle sales returns.",
                    &[VIEW, crate::RETURNS_MANAGE, crate::COUNTER_REVERSE],
                ),
                RoleDefinition::extension(bilibi_company::SALES_ROLE, &[VIEW, crate::MARGIN_VIEW, MANAGE, CONFIRM, crate::follow_up::MANAGE]),
            ],
            system_principals: &[
                bilibi_authz::SystemPrincipalDefinition {
                    name: crate::packing_subscriber::PACKING_PRINCIPAL,
                    capabilities: &[MANAGE],
                },
                bilibi_authz::SystemPrincipalDefinition {
                    name: crate::quotation_mail_worker::MONITOR,
                    capabilities: &[crate::quotation_mail_worker::MAIL_FAIL],
                },
            ],
        },
    )
}
// Sales is ordinary account maintenance work: this extension adds only commerce.sales.*
// permissions to it. Never list tenant_owner or any role that grants access, pay, bank or
// identity data, or bulk export. The ID and module must match the vocabulary entry above.
inventory::submit! {
    Contribution::new(
        bilibi_authz::ORDINARY_JOBS,
        "commerce/sales.vocabulary",
        provenance!(),
        &bilibi_authz::OrdinaryJobs(&[bilibi_company::SALES_ROLE]),
    )
}
inventory::submit! {Contribution::new(EVENTS, crate::operations::ORDER_CREATED, provenance!(), &EventType{version:1})}
inventory::submit! {Contribution::new(EVENTS, crate::operations::ORDER_TRANSITIONED, provenance!(), &EventType{version:1})}
inventory::submit! {Contribution::new(EVENTS, crate::operations::CONFIRMED, provenance!(), &EventType{version:2})}
inventory::submit! {Contribution::new(EVENTS, crate::operations::STATUS_CHANGED, provenance!(), &EventType{version:2})}
inventory::submit! {Contribution::new(EVENTS, crate::operations::DELIVERED, provenance!(), &EventType{version:1})}
inventory::submit! {Contribution::new(EVENTS, crate::operations::RETURN_RECEIVED, provenance!(), &EventType{version:2})}
inventory::submit! {Contribution::new(EVENTS, crate::counter_sale::COUNTER_SALE_POSTED, provenance!(), &EventType{version:1})}
inventory::submit! {Contribution::new(EVENTS, crate::operations::counter_undo::COUNTER_SALE_UNDONE, provenance!(), &EventType{version:1})}
inventory::submit! {
    Contribution::new(
        PAGE_WRITES,
        PAGES,
        provenance!(),
        &PageWrites {
            service: PAGES,
            contracts: &[
                ("grid", "base.grid.view.save"),
                ("grid", "base.grid.view.delete"),
                ("create_delivery", "commerce.sales.delivery.create"),
                ("save_delivery_lot", "commerce.sales.delivery.update"),
                ("delivery_transition", "commerce.sales.delivery.transition"),
                ("confirm_action", "commerce.sales.delivery.transition"),
                ("create_return", "commerce.sales.return.create"),
                ("return_transition", "commerce.sales.return.transition"),
                ("confirm_action", "commerce.sales.return.transition"),
                ("create_quotation", "commerce.sales.quotation.create"),
                ("duplicate_quotation", "commerce.sales.quotation.duplicate"),
                ("send_quotation_email", "commerce.sales.quotation.send_email"),
                ("save_grid_lines", "commerce.sales.quotation.update"),
                ("save_quotation_field", "commerce.sales.quotation.update"),
                ("pick_customer", "core.company.create"),
                ("pick_customer", "commerce.sales.quotation.update"),
                ("pick_quotation_contact", "commerce.sales.quotation.update"),
                ("clear_quotation_contact", "commerce.sales.quotation.update"),
                ("save_quotation_custom", "commerce.sales.quotation.update"),
                ("pick_quotation_custom_ref", "commerce.sales.quotation.update"),
                ("clear_quotation_custom_ref", "commerce.sales.quotation.update"),
                ("quotation_transition", "commerce.sales.quotation.transition"),
                ("confirm_action", "commerce.sales.quotation.transition"),
                ("create_order", "commerce.sales.order.create"),
                ("order_from_quotation", "commerce.sales.order.create"),
                (
                    "copy_order_to_quotation",
                    "commerce.sales.order.copy_to_quotation",
                ),
                ("save_grid_lines", "commerce.sales.order.update"),
                ("save_order_field", "commerce.sales.order.update"),
                ("pick_customer", "commerce.sales.order.update"),
                ("save_order_custom", "commerce.sales.order.update"),
                ("pick_order_custom_ref", "commerce.sales.order.update"),
                ("clear_order_custom_ref", "commerce.sales.order.update"),
                ("save_shipping_field", "commerce.sales.order.update_shipping"),
                ("order_transition", "commerce.sales.order.transition"),
                ("create_order", "commerce.sales.counter_sale.post"),
                ("counter_pay", "commerce.sales.counter_sale.post"),
                ("counter_undo", "commerce.sales.counter_sale.undo"),
                ("undo_counter_sale", "commerce.sales.counter_sale.undo"),
                ("save_product_counter_rule", "commerce.sales.product_rule.save"),
                ("confirm_action", "commerce.sales.order.transition"),
                ("create_invoice", "commerce.sales.document.invoice"),
                ("save_incoterm", "commerce.sales.incoterm.save"),
                ("save_incoterm_field", "commerce.sales.incoterm.save"),
                ("toggle_incoterm", "commerce.sales.incoterm.set_active"),
                ("create_payment_term", "commerce.sales.payment_term.create"),
                ("update_payment_term", "commerce.sales.payment_term.update"),
                ("toggle_payment_term", "commerce.sales.payment_term.set_active"),
                ("create_customer_group", "commerce.sales.customer_group.create"),
                ("save_group_field", "commerce.sales.customer_group.update"),
                ("toggle_customer_group", "commerce.sales.customer_group.update"),
                ("assign_group_member", "commerce.sales.customer_group.assign"),
                ("remove_group_member", "commerce.sales.customer_group.remove_member"),
                ("create_price_tier", "commerce.sales.price_tier.create"),
                ("update_price_tier", "commerce.sales.price_tier.update"),
                ("toggle_price_tier", "commerce.sales.price_tier.set_active"),
            ],
            pending: Pending::None,
        },
    )
}
macro_rules! route {
    ($id:literal, $path:literal, $op:literal) => {
        inventory::submit! {
            Contribution::new(
                ROUTES,
                $id,
                provenance!(),
                &Route {
                    company_scope: CompanyScope::Company,
                    method: Method::Get,
                    path: $path,
                    service: PAGES,
                    operation: $op,
                    access: Access::Capability(VIEW),
                    framed: true,
                },
            )
        }
    };
}
route!(
    "commerce/sales.quotations",
    "/commerce/quotations",
    "quotations"
);
route!(
    "commerce/sales.quotation",
    "/commerce/quotations/{id}",
    "quotation"
);
route!("commerce/sales.orders", "/commerce/sales-orders", "orders");
route!(
    "commerce/sales.order",
    "/commerce/sales-orders/{id}",
    "order"
);
route!(
    "commerce/sales.deliveries",
    "/commerce/delivery-orders",
    "deliveries"
);
route!(
    "commerce/sales.delivery",
    "/commerce/delivery-orders/{id}",
    "delivery"
);
route!(
    "commerce/sales.returns",
    "/commerce/sales-returns",
    "returns"
);
route!(
    "commerce/sales.return",
    "/commerce/sales-returns/{id}",
    "return"
);
route!(
    "commerce/sales.customer_prices",
    "/commerce/customer-prices",
    "customer_prices"
);
route!(
    "commerce/sales.incoterms",
    "/commerce/incoterms",
    "incoterms"
);
route!(
    "commerce/sales.payment_terms",
    "/commerce/payment-terms",
    "payment_terms"
);

bilibi_menu::contribute!(
    "commerce/sales",
    MenuItem::container("commerce", "Commerce")
        .icon("clipboard-document-list")
        .order(54)
);
bilibi_menu::contribute!(
    "commerce/sales",
    MenuItem::page("commerce.quotations", "Quotations", "/commerce/quotations")
        .company_scoped()
        .under("commerce")
        .requires(Requirement::Capability(VIEW))
        .order(20)
);
bilibi_menu::contribute!(
    "commerce/sales",
    MenuItem::page("commerce.orders", "Sales orders", "/commerce/sales-orders")
        .company_scoped()
        .under("commerce")
        .requires(Requirement::Capability(VIEW))
        .order(30)
);
bilibi_menu::contribute!(
    "commerce/sales",
    MenuItem::page(
        "commerce.deliveries",
        "Delivery orders",
        "/commerce/delivery-orders"
    )
    .company_scoped()
    .under("commerce")
    .requires(Requirement::Capability(VIEW))
    .order(40)
);
bilibi_menu::contribute!(
    "commerce/sales",
    MenuItem::page(
        "commerce.returns",
        "Sales returns",
        "/commerce/sales-returns"
    )
    .company_scoped()
    .under("commerce")
    .requires(Requirement::Capability(VIEW))
    .order(50)
);
bilibi_menu::contribute!(
    "commerce/sales",
    MenuItem::page(
        "commerce.customer_prices",
        "Customer prices",
        "/commerce/customer-prices"
    )
    .company_scoped()
    .under("commerce")
    .requires(Requirement::Capability(VIEW))
    .order(60)
);
bilibi_menu::contribute!(
    "commerce/sales",
    MenuItem::page("commerce.incoterms", "Incoterms", "/commerce/incoterms")
        .company_scoped()
        .under("commerce")
        .requires(Requirement::Capability(VIEW))
        .order(70)
);
bilibi_menu::contribute!(
    "commerce/sales",
    MenuItem::page(
        "commerce.payment_terms",
        "Payment terms",
        "/commerce/payment-terms"
    )
    .company_scoped()
    .under("commerce")
    .requires(Requirement::Capability(VIEW))
    .order(80)
);
inventory::submit! {
    Contribution::new(
        bilibi_module_registry::contributions::DOWNLOADS,
        "commerce/sales.delivery-pdf",
        provenance!(),
        &bilibi_module_registry::contributions::Download {
            path: "/commerce/delivery-orders/{id}/pdf",
            service: crate::print::SERVICE,
            operation: "delivery_pdf",
            access: Access::Capability(VIEW),
        },
    )
}
inventory::submit! {
    Contribution::new(
        bilibi_module_registry::contributions::DOWNLOADS,
        "commerce/sales.quotation-pdf",
        provenance!(),
        &bilibi_module_registry::contributions::Download {
            path: "/commerce/quotations/{id}/pdf",
            service: crate::quotation_print::SERVICE,
            operation: "quotation_pdf",
            access: Access::Capability(VIEW),
        },
    )
}
inventory::submit! {
    Contribution::new(
        bilibi_module_registry::contributions::DOWNLOADS,
        "commerce/sales.counter-receipt-pdf",
        provenance!(),
        &bilibi_module_registry::contributions::Download {
            path: "/commerce/sales-orders/{id}/receipt.pdf",
            service: crate::receipt_print::SERVICE,
            operation: "counter_receipt_pdf",
            access: Access::Capability(VIEW),
        },
    )
}
inventory::submit! {
    Contribution::new(
        EMBEDS,
        "commerce/sales.product-counter",
        provenance!(),
        &Embed {
            slot: "product.counter",
            context: EmbedContext::Record {
                kind: "core/product",
            },
            service: PAGES,
            operation: "product_counter",
            access: Access::Capability(VIEW),
        },
    )
}
