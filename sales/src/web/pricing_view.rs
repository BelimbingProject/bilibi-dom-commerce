//! Rendering for the customer price tiers and customer groups page.
use super::{format_price, format_quantity, pricing::PricingState, render, title_case};
use askama::Template;
use bilibi_database::Result;
use bilibi_records::Resolved;
use bilibi_ui::*;

#[derive(Template)]
#[template(
    source = r#"<span class="block truncate" title="{{ label }}">{{ label }}</span>"#,
    ext = "html"
)]
struct TruncatedLabel<'a> {
    label: &'a str,
}

#[derive(Template)]
#[template(
    source = r#"<span class="block max-w-28 lg:max-w-none truncate" title="{{ label }}">{{ label }}</span>"#,
    ext = "html"
)]
struct BoundedLabel<'a> {
    label: &'a str,
}

pub(super) fn render_product_cell(pid: i64, res: &Resolved, framed: bool) -> Result<Html> {
    match (res.label.as_deref(), res.path.as_deref()) {
        (Some(label), Some(href)) => render(&RecordLink {
            workspace: framed,
            kind: res.module.unwrap_or_default(),
            record_id: &res.id,
            href,
            class: "max-w-28 lg:max-w-none min-w-0 hover:underline",
            body: render(&TruncatedLabel { label })?,
        }),
        (Some(label), None) => render(&BoundedLabel { label }),
        (None, _) => render(&res.pill(format!("tier-product-{pid}"), framed)),
    }
}

fn field(state: &PricingState, key: &str, label: &str) -> Field {
    Field::in_form("form", key)
        .label(label)
        .value(state.form.get(key).cloned().unwrap_or_default())
        .errors(state.errors.get(key).cloned().unwrap_or_default())
}

fn format_date(state: &PricingState, raw: Option<&str>) -> String {
    raw.and_then(|s| s.parse::<jiff::civil::Date>().ok())
        .map(|d| state.display.render_date(d))
        .unwrap_or_default()
}

pub(super) fn render_view(state: &PricingState) -> Result<Html> {
    let mut flash = NO_FLASH;
    if let Some((kind, msg)) = &state.flash {
        match kind {
            StatusKind::Success => flash.success = msg,
            _ => flash.error = msg,
        }
    }
    let mut q_tiers = state.list.to_params();
    q_tiers.insert("tab".into(), "tiers".into());
    let mut q_groups = state.list.to_params();
    q_groups.insert("tab".into(), "groups".into());
    let tabs_html = render(&Tabs {
        id: "pricing-tabs",
        label: "Customer pricing views",
        class: "",
        tabs: vec![
            Tab::patch(
                &params::address("/commerce/customer-prices", &q_tiers),
                "Price tiers",
                state.tab == "tiers",
            ),
            Tab::patch(
                &params::address("/commerce/customer-prices", &q_groups),
                "Customer groups",
                state.tab == "groups",
            ),
        ],
    })?;

    let company_choices: Vec<Choice> = state
        .companies
        .iter()
        .map(|co| Choice::new(&co.name, co.id.to_string()))
        .collect();
    let controls = vec![
        ToolbarControl::search(
            "pricing-search",
            "search",
            "Search",
            &state.list.search,
            "Customer, group or currency",
        ),
        ToolbarControl::select(
            "pricing-company",
            "company",
            "Company",
            state.list.filters.get("company").map_or("", String::as_str),
            company_choices,
        ),
        ToolbarControl::select(
            "pricing-status",
            "status",
            "Status",
            state
                .list
                .filters
                .get("status")
                .map_or("active", String::as_str),
            vec![Choice::new("Active", "active"), Choice::new("All", "all")],
        ),
    ];
    let toolbar = render(&FilterToolbar::new("pricing-filters", controls))?;

    let body = if state.tab == "groups" {
        let mut cols = vec![
            FlexColumn::new("code", "code", "Code"),
            FlexColumn::new("name", "name", "Name"),
            FlexColumn::new("members", "members", "Customers"),
        ];
        if state.manage {
            cols.push(FlexColumn::new("active", "active", "Active"));
        }
        cols.push(FlexColumn::new("actions", "actions", "Members"));
        let rows = state
            .groups
            .iter()
            .map(|g| {
                let id_str = g.id.to_string();
                let mut name_field = InlineField::new(
                    format!("group-{}", g.id),
                    "name",
                    format!("Edit {}", g.code),
                    g.name.clone(),
                )
                .version(g.revision)
                .status(state.statuses.get(&format!("group-{}", g.id)));
                name_field.id_value = id_str.clone();
                name_field.save_event = "save_group_field".into();
                name_field.editable = state.manage;

                let btn_id = format!("group-members-{}", g.id);
                let mut btn = IconButton::new("view", "Manage members");
                btn.id = &btn_id;
                btn.event = "select_group";
                btn.name = "value";
                btn.value = &id_str;

                let mut row = FlexRow::new(id_str.clone())
                    .slot("code", Html::text(&g.code))
                    .slot("name", render(&InlineEdit { field: name_field })?)
                    .slot("members", Html::text(&g.member_count.to_string()))
                    .slot("actions", render(&btn)?);
                if state.manage {
                    let toggle_id = format!("group-active-{}", g.id);
                    let toggle = render(&Toggle {
                        on: g.active,
                        label: "Active",
                        id: &toggle_id,
                        event: "toggle_customer_group",
                        name: "value",
                        value: &id_str,
                        disabled: false,
                    })?;
                    row = row.slot("active", toggle);
                }
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut table = FlexTable::new("customer-groups-table", cols, rows);
        table.caption = "Customer groups";
        table.framed = false;
        if state.groups.is_empty() {
            table.empty = Some(TableEmpty::State(EmptyState::missing(
                "No customer groups yet",
                "Create a customer price group to share tiers across customers.",
            )));
        }
        render(&table)?
    } else {
        let mut cols = vec![
            FlexColumn::new("target", "target", "Customer or group")
                .short("Target")
                .fixed()
                .unsortable(),
            FlexColumn::new("product", "product", "Product")
                .fixed()
                .unsortable(),
            FlexColumn::new("currency", "currency", "Currency")
                .fixed()
                .unsortable(),
            FlexColumn::new("min_qty", "min_qty", "Min quantity")
                .short("Min qty")
                .typed(ColumnType::Decimal)
                .right()
                .fixed()
                .unsortable(),
            FlexColumn::new("unit_price", "unit_price", "Unit price")
                .typed(ColumnType::Decimal)
                .right()
                .fixed()
                .unsortable(),
            FlexColumn::new("valid_from", "valid_from", "Valid from")
                .fixed()
                .unsortable(),
            FlexColumn::new("valid_to", "valid_to", "Valid to")
                .fixed()
                .unsortable(),
        ];
        if state.manage {
            cols.push(
                FlexColumn::new("active", "active", "Active")
                    .fixed()
                    .unsortable(),
            );
            cols.push(
                FlexColumn::new("actions", "actions", "Actions")
                    .fixed()
                    .unsortable(),
            );
        }
        let rows = state
            .tiers
            .iter()
            .map(|t| {
                let target_label = if t.target_kind == "customer" {
                    let code = t.customer_code.as_deref().unwrap_or("");
                    let name =
                        state.customer_name(t.customer_kind.as_deref(), t.customer_code.as_deref());
                    let display = if !name.is_empty() { name } else { code };
                    let kind_label = title_case(t.customer_kind.as_deref().unwrap_or(""));
                    if kind_label.is_empty() {
                        display.to_owned()
                    } else {
                        format!("{display} · {kind_label}")
                    }
                } else {
                    let name = t.group_name.as_deref().unwrap_or("");
                    let code = t.group_code.as_deref().unwrap_or("");
                    let display = if !name.is_empty() { name } else { code };
                    format!("Group · {display}")
                };
                let product_cell = state
                    .product_pills
                    .get(&t.product_id)
                    .cloned()
                    .unwrap_or_else(|| Html::text(&format!("Product {}", t.product_id)));
                let mut row = FlexRow::new(t.id.to_string())
                    .cell("target", Cell::text(target_label))
                    .slot("product", product_cell)
                    .cell("currency", Cell::text(t.currency_code.as_str()))
                    .cell(
                        "min_qty",
                        Cell::text(match t.min_quantity.as_deref() {
                            Some(q) => format_quantity(q),
                            None => "Any".into(),
                        }),
                    )
                    .cell(
                        "unit_price",
                        Cell::text(format_price(
                            &t.unit_price,
                            state.places_of(&t.currency_code),
                        )),
                    )
                    .cell(
                        "valid_from",
                        Cell::text(format_date(state, t.valid_from.as_deref())),
                    )
                    .cell(
                        "valid_to",
                        Cell::text(format_date(state, t.valid_to.as_deref())),
                    );
                if state.manage {
                    let id_str = t.id.to_string();
                    let toggle_id = format!("tier-active-{}", t.id);
                    let toggle = render(&Toggle {
                        on: t.active,
                        label: "Active",
                        id: &toggle_id,
                        event: "toggle_price_tier",
                        name: "value",
                        value: &id_str,
                        disabled: false,
                    })?;
                    let edit_id = format!("tier-edit-{}", t.id);
                    let mut edit = IconButton::new("edit", "Edit price tier");
                    edit.id = &edit_id;
                    edit.event = "edit_tier";
                    edit.name = "value";
                    edit.value = &id_str;
                    row = row.slot("active", toggle).slot("actions", render(&edit)?);
                }
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut table = FlexTable::new("price-tiers-table", cols, rows)
            .phone_table()
            .phone_columns(if state.manage {
                &[
                    "target",
                    "product",
                    "min_qty",
                    "unit_price",
                    "currency",
                    "valid_from",
                    "valid_to",
                    "active",
                    "actions",
                ]
            } else {
                &[
                    "target",
                    "product",
                    "min_qty",
                    "unit_price",
                    "currency",
                    "valid_from",
                    "valid_to",
                ]
            });
        table.caption = "Price tiers";
        table.framed = false;
        if state.tiers.is_empty() {
            table.empty = Some(TableEmpty::State(EmptyState::missing(
                "No price tiers yet",
                "Add a customer or customer-group price tier.",
            )));
        }
        render(&table)?
    };

    let mut form_fields = Vec::new();
    let mut currency_combo = None;
    let form_title;
    let form_event;
    if state.editing_tier.is_some() {
        form_title = "Edit price tier";
        form_event = "update_price_tier";
        form_fields.push(field(state, "min_quantity", "Minimum quantity (optional)"));
        form_fields.push(field(state, "unit_price", "Unit price").required());
        form_fields.push(field(state, "valid_from", "Valid from").kind(InputKind::Date));
        form_fields.push(field(state, "valid_to", "Valid to").kind(InputKind::Date));
    } else if state.tab == "groups" {
        form_title = "New customer group";
        form_event = "create_customer_group";
        form_fields.push(field(state, "code", "Code").required());
        form_fields.push(field(state, "name", "Name").required());
    } else {
        form_title = "New price tier";
        form_event = "create_price_tier";
        let target_kind = state
            .form
            .get("target_kind")
            .map(String::as_str)
            .unwrap_or("customer");
        form_fields.push(
            field(state, "target_kind", "Applies to")
                .kind(InputKind::Select)
                .required()
                .options(vec![
                    Choice::new("Customer", "customer"),
                    Choice::new("Customer group", "group"),
                ]),
        );
        if target_kind == "customer" {
            form_fields.push(
                field(state, "customer_kind", "Customer type")
                    .kind(InputKind::Select)
                    .required()
                    .options(vec![
                        Choice::new("Company", "company"),
                        Choice::new("Person", "person"),
                    ]),
            );
            form_fields.push(
                field(state, "customer_code", "Customer code")
                    .required()
                    .hint("Use the code from Companies or Contacts."),
            );
        } else {
            form_fields.push(
                field(state, "group_id", "Customer group")
                    .kind(InputKind::Select)
                    .required()
                    .options(
                        state
                            .groups
                            .iter()
                            .filter(|g| g.active)
                            .map(|g| {
                                Choice::new(format!("{} ({})", g.name, g.code), g.id.to_string())
                            })
                            .collect(),
                    ),
            );
        }
        currency_combo = Some(
            Combobox::new("form-currency_code", "form[currency_code]")
                .label("Currency")
                .options(state.currency_choices.clone())
                .value(state.form.get("currency_code").cloned().unwrap_or_default())
                .errors(
                    state
                        .errors
                        .get("currency_code")
                        .cloned()
                        .unwrap_or_default(),
                ),
        );
        form_fields.push(field(state, "min_quantity", "Minimum quantity (optional)"));
        form_fields.push(field(state, "unit_price", "Unit price").required());
        form_fields.push(field(state, "valid_from", "Valid from").kind(InputKind::Date));
        form_fields.push(field(state, "valid_to", "Valid to").kind(InputKind::Date));
    }

    let selected_group = state
        .selected_group_id
        .and_then(|id| state.groups.iter().find(|g| g.id == id));
    let (members_title, members_table, member_fields) = if let Some(group) = selected_group {
        let mut cols = vec![
            FlexColumn::new("kind", "kind", "Type"),
            FlexColumn::new("code", "code", "Customer"),
        ];
        if state.manage {
            cols.push(FlexColumn::new("remove", "remove", "Remove"));
        }
        let rows = state
            .group_members
            .iter()
            .map(|m| {
                let name = state.customer_name(Some(&m.customer_kind), Some(&m.customer_code));
                let mut row = FlexRow::new(m.id.to_string())
                    .slot("kind", Html::text(&title_case(&m.customer_kind)))
                    .slot("code", super::customer_cell(name, &m.customer_code)?);
                if state.manage {
                    let val = format!("{}:{}", m.customer_kind, m.customer_id);
                    let del_id = format!("member-remove-{}", m.id);
                    let mut del = IconButton::new("delete", "Remove customer");
                    del.id = &del_id;
                    del.kind = IconKind::Danger;
                    del.event = "remove_group_member";
                    del.name = "value";
                    del.value = &val;
                    row = row.slot("remove", render(&del)?);
                }
                Ok(row)
            })
            .collect::<Result<Vec<_>>>()?;
        let mut tbl = FlexTable::new("group-members-table", cols, rows);
        tbl.caption = "Group members";
        tbl.framed = false;
        if state.group_members.is_empty() {
            tbl.empty = Some(TableEmpty::State(EmptyState::missing(
                "No customers in this group",
                "Use Add customer to include customers in this group.",
            )));
        }
        let m_fields = vec![
            Field::in_form("member", "customer_kind")
                .label("Customer type")
                .kind(InputKind::Select)
                .required()
                .value(
                    state
                        .member_form
                        .get("customer_kind")
                        .cloned()
                        .unwrap_or_else(|| "company".into()),
                )
                .options(vec![
                    Choice::new("Company", "company"),
                    Choice::new("Person", "person"),
                ])
                .errors(
                    state
                        .member_errors
                        .get("customer_kind")
                        .cloned()
                        .unwrap_or_default(),
                ),
            Field::in_form("member", "customer_code")
                .label("Customer code")
                .required()
                .value(
                    state
                        .member_form
                        .get("customer_code")
                        .cloned()
                        .unwrap_or_default(),
                )
                .errors(
                    state
                        .member_errors
                        .get("customer_code")
                        .cloned()
                        .unwrap_or_default(),
                ),
        ];
        (
            format!("Members of {} ({})", group.name, group.code),
            render(&tbl)?,
            m_fields,
        )
    } else {
        (String::new(), Html::EMPTY, Vec::new())
    };

    let manage = state.manage && state.selected_company.is_some();
    let noun = if state.tab == "groups" {
        "Customer group"
    } else {
        "Price tier"
    };
    let header_actions = if manage {
        render(&CreateButton {
            id: "pricing-new",
            noun,
            event: "new",
            button_type: "button",
            ..CreateButton::default()
        })?
    } else {
        Html::EMPTY
    };
    let members_actions = if manage && selected_group.is_some() {
        render(&Button {
            id: "group-add-member",
            button_type: "button",
            event: "open_add_member",
            body: Html::text("Add customer"),
            ..Button::default()
        })?
    } else {
        Html::EMPTY
    };

    render(&PricingView {
        header_actions,
        editing: state.creating || state.editing_tier.is_some(),
        show_picker: state.creating && state.tab == "tiers",
        picker: state.picker_html.clone(),
        currency: currency_combo,
        form_title,
        form_event,
        flash,
        tabs: tabs_html,
        toolbar,
        body,
        fields: form_fields,
        show_members: state.tab == "groups" && selected_group.is_some(),
        members_title,
        members_count: state.group_members.len(),
        members_actions,
        members_table,
        adding_member: state.tab == "groups" && selected_group.is_some() && state.adding_member,
        member_fields,
        member_errors: state.member_errors.values().flatten().cloned().collect(),
        errors: state.errors.values().flatten().cloned().collect(),
    })
}

#[derive(Template)]
#[template(path = "pricing.html")]
struct PricingView<'a> {
    header_actions: Html,
    editing: bool,
    show_picker: bool,
    picker: Html,
    currency: Option<Combobox>,
    form_title: &'a str,
    form_event: &'a str,
    flash: FlashMap<'a>,
    tabs: Html,
    toolbar: Html,
    body: Html,
    fields: Vec<Field>,
    show_members: bool,
    members_title: String,
    members_count: usize,
    members_actions: Html,
    members_table: Html,
    adding_member: bool,
    member_fields: Vec<Field>,
    member_errors: Vec<String>,
    errors: Vec<String>,
}
