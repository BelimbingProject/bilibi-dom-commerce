//! Customizable 80 mm counter receipt print layout contract (`commerce.sales.counter_receipt`).
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_templates::{
    PrintContract, PrintDefault, PrintFacts, PrintField, PrintKind, PrintValue, PRINT_CATALOGUE,
};
use jiff::civil::date;
use rust_decimal::Decimal;

pub(crate) const KEY: &str = "commerce.sales.counter_receipt";
const CURRENCY: &str = "MYR";
const SAMPLE_PRICE: Decimal = Decimal::from_parts(1200, 0, 0, false, 2);
const SAMPLE_SUBTOTAL: Decimal = Decimal::from_parts(2264, 0, 0, false, 2);
const SAMPLE_TAX: Decimal = Decimal::from_parts(136, 0, 0, false, 2);
const SAMPLE_TOTAL: Decimal = Decimal::from_parts(2400, 0, 0, false, 2);
const SAMPLE_TENDERED: Decimal = Decimal::from_parts(5000, 0, 0, false, 2);
const SAMPLE_CHANGE: Decimal = Decimal::from_parts(2600, 0, 0, false, 2);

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

const fn unrequired(mut definition: PrintField) -> PrintField {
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

const LINE_COLUMNS: &[PrintField] = &[
    text(
        "description",
        &[("en", "Item"), ("ms", "Item")],
        "Butter croissant",
    ),
    field(
        "quantity",
        &[("en", "Qty"), ("ms", "Ktt")],
        PrintKind::Decimal,
        PrintValue::Decimal(Decimal::from_parts(2, 0, 0, false, 0)),
    ),
    money(
        "unit_price",
        &[("en", "Price"), ("ms", "Harga")],
        SAMPLE_PRICE,
    ),
    money("total", &[("en", "Total"), ("ms", "Jumlah")], SAMPLE_TOTAL),
];

const SAMPLE_LINE_ROW: PrintFacts<'static> = &[
    ("description", LINE_COLUMNS[0].sample),
    ("quantity", LINE_COLUMNS[1].sample),
    ("unit_price", LINE_COLUMNS[2].sample),
    ("total", LINE_COLUMNS[3].sample),
];

const TENDER_COLUMNS: &[PrintField] = &[
    unrequired(text(
        "method",
        &[("en", "Method"), ("ms", "Kaedah")],
        "Cash",
    )),
    unrequired(money(
        "tendered",
        &[("en", "Tendered"), ("ms", "Dibayar")],
        SAMPLE_TENDERED,
    )),
    unrequired(money(
        "applied",
        &[("en", "Applied"), ("ms", "Digunakan")],
        SAMPLE_TOTAL,
    )),
];

const SAMPLE_TENDER_ROW: PrintFacts<'static> = &[
    ("method", TENDER_COLUMNS[0].sample),
    ("tendered", TENDER_COLUMNS[1].sample),
    ("applied", TENDER_COLUMNS[2].sample),
];

pub(crate) static CONTRACT: PrintContract = PrintContract {
    key: KEY,
    label: "Counter receipt",
    version: "1",
    states: &["confirmed", "undone"],
    fields: &[
        text(
            "issuer",
            &[("en", "Seller"), ("ms", "Penjual")],
            "Example Shop Sdn Bhd\nRegistration no.: 202001001234\n12 Market Way, Kuala Lumpur",
        ),
        text("number", &[("en", "No."), ("ms", "No.")], "#42"),
        field(
            "price_on",
            &[("en", "Date"), ("ms", "Tarikh")],
            PrintKind::Date,
            PrintValue::Date(date(2026, 12, 25)),
        ),
        text("status", &[("en", "Status"), ("ms", "Status")], "Paid"),
        optional(text(
            "customer",
            &[("en", "Customer"), ("ms", "Pelanggan")],
            "Walk-in customer",
        )),
        optional(text(
            "reference",
            &[("en", "Reference"), ("ms", "Rujukan")],
            "Counter sale 2026-12-25",
        )),
        field(
            "lines",
            &[("en", "Items"), ("ms", "Butiran")],
            PrintKind::Rows(LINE_COLUMNS),
            PrintValue::Rows(&[SAMPLE_LINE_ROW]),
        ),
        money(
            "subtotal",
            &[("en", "Subtotal"), ("ms", "Subjumlah")],
            SAMPLE_SUBTOTAL,
        ),
        money("tax_total", &[("en", "Tax"), ("ms", "Cukai")], SAMPLE_TAX),
        money("total", &[("en", "Total"), ("ms", "Jumlah")], SAMPLE_TOTAL),
        optional(field(
            "tenders",
            &[("en", "Payment"), ("ms", "Bayaran")],
            PrintKind::Rows(TENDER_COLUMNS),
            PrintValue::Rows(&[SAMPLE_TENDER_ROW]),
        )),
        optional(money(
            "change_due",
            &[("en", "Change"), ("ms", "Baki")],
            SAMPLE_CHANGE,
        )),
    ],
    base_language: "en",
    defaults: &[
        PrintDefault {
            language: "en",
            version: "1",
            layout: include_str!("../prints/counter_receipt.en.json"),
        },
        PrintDefault {
            language: "ms",
            version: "1",
            layout: include_str!("../prints/counter_receipt.ms.json"),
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
