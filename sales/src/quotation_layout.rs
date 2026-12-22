//! Default customizable print layout contract for quotations.
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_templates::{
    PrintContract, PrintDefault, PrintFacts, PrintField, PrintKind, PrintValue, PRINT_CATALOGUE,
};
use jiff::civil::date;
use rust_decimal::Decimal;

pub(crate) const KEY: &str = "commerce.sales.quotation";
const CURRENCY: &str = "MYR";
const UNIT_PRICE: Decimal = Decimal::from_parts(14500, 0, 0, false, 2);
const SUBTOTAL: Decimal = Decimal::from_parts(29000, 0, 0, false, 2);
const TAX: Decimal = Decimal::from_parts(1740, 0, 0, false, 2);
const TOTAL: Decimal = Decimal::from_parts(30740, 0, 0, false, 2);

const fn field(
    id: &'static str,
    labels: &'static [(&'static str, &'static str)],
    kind: PrintKind,
    sample: PrintValue<'static>,
) -> PrintField {
    PrintField {
        id,
        labels,
        kind,
        optional: false,
        required_output: true,
        sample,
    }
}

const fn optional(mut definition: PrintField) -> PrintField {
    definition.optional = true;
    definition.required_output = false;
    definition
}

const fn text(
    id: &'static str,
    labels: &'static [(&'static str, &'static str)],
    sample: &'static str,
) -> PrintField {
    field(id, labels, PrintKind::Text, PrintValue::Text(sample))
}

const fn money(
    id: &'static str,
    labels: &'static [(&'static str, &'static str)],
    amount: Decimal,
) -> PrintField {
    field(
        id,
        labels,
        PrintKind::Money,
        PrintValue::Money {
            amount,
            currency: CURRENCY,
            places: 2,
        },
    )
}

const COLUMNS: &[PrintField] = &[
    field(
        "line",
        &[("en", "Line"), ("ms", "Baris")],
        PrintKind::Integer,
        PrintValue::Integer(1),
    ),
    optional(text(
        "product",
        &[("en", "Product code"), ("ms", "Kod produk")],
        "EXAMPLE-14",
    )),
    text(
        "description",
        &[("en", "Description"), ("ms", "Perihal")],
        "Annual support",
    ),
    field(
        "quantity",
        &[("en", "Quantity"), ("ms", "Kuantiti")],
        PrintKind::Decimal,
        PrintValue::Decimal(Decimal::from_parts(2, 0, 0, false, 0)),
    ),
    text("unit", &[("en", "Unit"), ("ms", "Unit")], "pcs"),
    money(
        "unit_price",
        &[("en", "Unit price"), ("ms", "Harga seunit")],
        UNIT_PRICE,
    ),
    optional(text(
        "tax_code",
        &[("en", "Tax code"), ("ms", "Kod cukai")],
        "SV",
    )),
    optional(text(
        "tax_rate",
        &[("en", "Tax rate"), ("ms", "Kadar cukai")],
        "6%",
    )),
    money("tax_total", &[("en", "Tax"), ("ms", "Cukai")], TAX),
    money(
        "total",
        &[("en", "Line total"), ("ms", "Jumlah baris")],
        TOTAL,
    ),
];

const SAMPLE_ROW: PrintFacts<'static> = &[
    ("line", COLUMNS[0].sample),
    ("product", COLUMNS[1].sample),
    ("description", COLUMNS[2].sample),
    ("quantity", COLUMNS[3].sample),
    ("unit", COLUMNS[4].sample),
    ("unit_price", COLUMNS[5].sample),
    ("tax_code", COLUMNS[6].sample),
    ("tax_rate", COLUMNS[7].sample),
    ("tax_total", COLUMNS[8].sample),
    ("total", COLUMNS[9].sample),
];

pub(crate) static CONTRACT: PrintContract = PrintContract {
    key: KEY,
    label: "Quotation",
    version: "1",
    states: &["draft", "sent", "accepted", "rejected", "expired"],
    fields: &[
        text(
            "number",
            &[("en", "Quotation"), ("ms", "Sebut harga")],
            "Q-12",
        ),
        text("status", &[("en", "Status"), ("ms", "Status")], "Sent"),
        field(
            "price_on",
            &[("en", "Pricing date"), ("ms", "Tarikh harga")],
            PrintKind::Date,
            PrintValue::Date(date(2026, 10, 15)),
        ),
        field(
            "valid_until",
            &[("en", "Valid until"), ("ms", "Sah sehingga")],
            PrintKind::Date,
            PrintValue::Date(date(2026, 11, 14)),
        ),
        text(
            "issuer",
            &[("en", "From"), ("ms", "Daripada")],
            "Example Trading Sdn Bhd\nRegistration no.: 202001001234\nTax ID: C1234567890\n12 Market Way, Kuala Lumpur",
        ),
        text(
            "customer",
            &[("en", "Customer"), ("ms", "Pelanggan")],
            "Example Customer Sdn Bhd\n44 Orchard Lane, Kuala Lumpur",
        ),
        optional(text(
            "contact",
            &[("en", "Contact"), ("ms", "Orang hubungan")],
            "Amina Rahman",
        )),
        optional(text(
            "reference",
            &[("en", "Reference"), ("ms", "Rujukan")],
            "RFQ-2026-08",
        )),
        optional(text(
            "incoterm",
            &[("en", "Incoterm"), ("ms", "Incoterm")],
            "FOB — Free On Board",
        )),
        optional(text(
            "payment_term",
            &[("en", "Payment term"), ("ms", "Terma pembayaran")],
            "NET30 — Net 30 days",
        )),
        PrintField {
            optional: true,
            ..field(
                "lines",
                &[("en", "Items"), ("ms", "Butiran")],
                PrintKind::Rows(COLUMNS),
                PrintValue::Rows(&[SAMPLE_ROW]),
            )
        },
        money(
            "subtotal",
            &[("en", "Subtotal"), ("ms", "Subjumlah")],
            SUBTOTAL,
        ),
        money("tax_total", &[("en", "Tax"), ("ms", "Cukai")], TAX),
        money("total", &[("en", "Total"), ("ms", "Jumlah")], TOTAL),
        optional(text(
            "notes",
            &[("en", "Notes"), ("ms", "Catatan")],
            "Prices are valid until the date shown above.",
        )),
    ],
    base_language: "en",
    defaults: &[
        PrintDefault {
            language: "en",
            version: "1",
            layout: include_str!("../prints/quotation.en.json"),
        },
        PrintDefault {
            language: "ms",
            version: "1",
            layout: include_str!("../prints/quotation.ms.json"),
        },
    ],
};

inventory::submit! {
    Contribution::new(
        PRINT_CATALOGUE,
        KEY,
        Provenance {
            module: crate::MODULE,
            source: file!(),
            line: line!(),
        },
        &CONTRACT,
    )
}
