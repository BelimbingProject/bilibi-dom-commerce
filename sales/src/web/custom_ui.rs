//! Shared UI rendering and event handling for `base/custom_fields` on quotations and sales orders.
use super::render;
use crate::custom;
use bilibi_custom_fields::{CustomFields, Definition, Kind};
use bilibi_database::{Db, Error, Result};
use bilibi_datetime::DisplayContext;
use bilibi_records::{Records, Reference};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    Combobox, CommitOutcome, CommitStates, CommitStatus, Field, Form, Html, InlineChoice,
    InlineEdit, InlineField, InlineLongText, InputKind, MultiSelect, RecordPicker,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap};

pub(super) fn custom_pairs_from_form(
    defs: &[Definition],
    form: &HashMap<String, String>,
) -> Vec<Value> {
    let mut out = Vec::new();
    for def in defs {
        let key_name = custom::name(&def.key);
        let Some(raw) = form.get(&key_name) else {
            continue;
        };
        let trimmed = raw.trim();
        match def.kind {
            Kind::Choices => {
                let codes = match bilibi_custom_fields::codes_value([trimmed]) {
                    Value::Array(arr) => arr,
                    _ => Vec::new(),
                };
                if !codes.is_empty() {
                    out.push(json!({"key": def.key, "values": codes}));
                }
            }
            Kind::Reference => {
                if let Some(id) = bilibi_custom_fields::picked(def, trimmed) {
                    out.push(json!({"key": def.key, "value": id}));
                } else if !trimmed.is_empty() && !trimmed.contains(':') {
                    out.push(json!({"key": def.key, "value": trimmed}));
                }
            }
            _ => {
                if !trimmed.is_empty() {
                    out.push(json!({"key": def.key, "value": trimmed}));
                }
            }
        }
    }
    out
}

pub(super) async fn render_create_controls(
    custom_fields: &CustomFields,
    records: &Records,
    db: &mut Db,
    scope: &Scope,
    defs: &[Definition],
    form: &HashMap<String, String>,
    errors: &BTreeMap<String, Vec<String>>,
    framed: bool,
) -> Result<Vec<Html>> {
    let mut controls = Vec::with_capacity(defs.len());
    for def in defs {
        let name = custom::name(&def.key);
        let val = form.get(&name).cloned().unwrap_or_default();
        let errs = errors.get(&name).cloned().unwrap_or_default();
        // A dependent field offers only the choices under the controlling
        // field's value on this form.
        let parent = def
            .parent_field
            .as_deref()
            .and_then(|key| form.get(&custom::name(key)))
            .map(String::as_str)
            .filter(|code| !code.is_empty());
        let html = match def.kind {
            Kind::Choice => {
                let client = db.get().await?;
                let opts = custom_fields
                    .choice_options(&**client, scope, def, &[], parent)
                    .await?;
                let mut combo = Combobox::new(format!("form-{name}"), format!("form[{name}]"))
                    .label(&def.label)
                    .options(opts)
                    .value(val)
                    .errors(errs);
                if let Some(help) = &def.help {
                    combo = combo.hint(help);
                }
                render(&combo)?
            }
            Kind::Choices => {
                let client = db.get().await?;
                let opts = custom_fields
                    .choice_options(&**client, scope, def, &[], parent)
                    .await?;
                let values: Vec<String> = val
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .collect();
                let mut ms = MultiSelect::new(format!("form-{name}"), format!("form[{name}]"))
                    .label(&def.label)
                    .options(opts)
                    .values(values)
                    .errors(errs);
                if let Some(help) = &def.help {
                    ms = ms.hint(help);
                }
                render(&ms)?
            }
            Kind::Reference => {
                let target = def.target.as_deref().unwrap_or("");
                let query = form
                    .get(&format!("{name}_search"))
                    .cloned()
                    .unwrap_or_default();
                let selected = if let Some(id) = bilibi_custom_fields::picked(def, &val) {
                    let resolved = records
                        .resolve(db, scope, &[Reference::new(target, &id)])
                        .await?;
                    resolved.into_iter().next().map(|r| {
                        (
                            format!("{target}:{id}"),
                            r.pill(format!("cf-create-{}-chosen", def.key), framed),
                        )
                    })
                } else {
                    None
                };
                let hits = if selected.is_none() && !query.is_empty() && !target.is_empty() {
                    let found = records.search(db, scope, &[target], &query).await?;
                    records.picker_hits(&found)
                } else {
                    Vec::new()
                };
                let mut picker = RecordPicker::new(
                    &format!("cf-create-{}", def.key),
                    "form",
                    &name,
                    &def.label,
                    &query,
                    &hits,
                    selected.as_ref().map(|(v, p)| (v.as_str(), p.clone())),
                    ("pick_create_custom_ref", "clear_create_custom_ref"),
                    errs,
                )
                .key(&def.key);
                if let Some(help) = &def.help {
                    picker = picker.hint(help);
                }
                render(&picker)?
            }
            _ => {
                let mut field = Field::in_form("form", &name)
                    .label(&def.label)
                    .value(val)
                    .errors(errs);
                if let Some(help) = &def.help {
                    field = field.hint(help);
                }
                field = match def.kind {
                    Kind::Date => field.kind(InputKind::Date),
                    Kind::LongText => field.kind(InputKind::Textarea),
                    Kind::Boolean => field.kind(InputKind::Switch),
                    Kind::Email => field.kind(InputKind::Email),
                    Kind::Phone => field.kind(InputKind::Tel),
                    Kind::Link => field.kind(InputKind::Url),
                    _ => field,
                };
                render(&field)?
            }
        };
        controls.push(html);
    }
    Ok(controls)
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn render_detail_facts(
    custom_fields: &CustomFields,
    records: &Records,
    db: &mut Db,
    scope: &Scope,
    display: &DisplayContext,
    doc_id: i64,
    doc_revision: i64,
    doc_kind: &str,
    defs: &[Definition],
    stored_map: &Value,
    statuses: &CommitStates,
    ref_queries: &HashMap<String, String>,
    editable: bool,
    framed: bool,
) -> Result<Vec<(String, String, Html)>> {
    let held_refs: Vec<(&str, Reference)> = defs
        .iter()
        .filter(|d| d.kind == Kind::Reference)
        .filter_map(|d| {
            let target = d.target.as_deref()?;
            let id = stored_map.get(&d.key)?.as_str()?;
            Some((d.key.as_str(), Reference::new(target, id)))
        })
        .collect();
    let ref_list: Vec<Reference> = held_refs.iter().map(|(_, r)| r.clone()).collect();
    let resolved_refs: HashMap<String, bilibi_records::Resolved> = if ref_list.is_empty() {
        HashMap::new()
    } else {
        held_refs
            .iter()
            .map(|(k, _)| (*k).to_owned())
            .zip(records.resolve(db, scope, &ref_list).await?)
            .collect()
    };

    let save_event = if doc_kind == "quotation" {
        "save_quotation_custom"
    } else {
        "save_order_custom"
    };
    let pick_event = if doc_kind == "quotation" {
        "pick_quotation_custom_ref"
    } else {
        "pick_order_custom_ref"
    };
    let clear_event = if doc_kind == "quotation" {
        "clear_quotation_custom_ref"
    } else {
        "clear_order_custom_ref"
    };

    let mut facts = Vec::with_capacity(defs.len());
    for def in defs {
        let name = custom::name(&def.key);
        let stored = stored_map.get(&def.key);
        let id_attr = format!("sales-{}", name.replace('_', "-"));

        if def.kind == Kind::Reference {
            let target = def.target.as_deref().unwrap_or("");
            let stored_id = stored.and_then(Value::as_str).unwrap_or_default();
            let pill = resolved_refs
                .get(&def.key)
                .filter(|_| !stored_id.is_empty())
                .map(|r| r.pill(format!("{id_attr}-chosen"), framed));
            let value_html = if editable {
                let query = ref_queries.get(&name).cloned().unwrap_or_default();
                let hits = if pill.is_none() && !query.is_empty() && !target.is_empty() {
                    let found = records.search(db, scope, &[target], &query).await?;
                    records.picker_hits(&found)
                } else {
                    Vec::new()
                };
                let errors = match statuses.get(&name) {
                    CommitStatus::Error(msg) => vec![msg],
                    _ => Vec::new(),
                };
                let selected_owned = pill.map(|p| (format!("{target}:{stored_id}"), p));
                let mut picker = RecordPicker::new(
                    &id_attr,
                    "custom_reference",
                    &name,
                    &def.label,
                    &query,
                    &hits,
                    selected_owned
                        .as_ref()
                        .map(|(v, p)| (v.as_str(), p.clone())),
                    (pick_event, clear_event),
                    errors,
                )
                .in_fact()
                .key(&def.key)
                .search_name(format!("custom_reference[{name}_search]"));
                if let Some(help) = &def.help {
                    picker = picker.hint(help);
                }
                let mut out = render(&Form {
                    id: &format!("{id_attr}-form"),
                    event: "custom_ref_search",
                    change: true,
                    body: render(&picker)?,
                    ..Form::default()
                })?;
                out.push(&render(&CommitOutcome::saved(
                    format!("{id_attr}-status"),
                    statuses.get(&name),
                ))?);
                out
            } else {
                match pill {
                    Some(p) => render(&p)?,
                    None => Html::text("—"),
                }
            };
            facts.push((def.label.clone(), name, value_html));
            continue;
        }

        let codes = bilibi_custom_fields::codes_of(stored);
        let value_str = if def.kind == Kind::Choices {
            codes.join(",")
        } else {
            stored
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let mut field = InlineField::new(
            id_attr,
            name.clone(),
            format!("Edit {}", def.label),
            value_str.clone(),
        )
        .version(doc_revision)
        .allow_empty()
        .status(statuses.get(&name));
        field.save_event = save_event.into();
        field.id_value = doc_id.to_string();
        field.editable = editable;
        if let Some(help) = &def.help {
            field.hint = help.clone();
        }
        // A dependent field offers only the choices under the record's value
        // of its controlling field.
        let parent = def
            .parent_field
            .as_deref()
            .and_then(|key| stored_map.get(key))
            .and_then(Value::as_str);
        let value_html = match def.kind {
            Kind::Choice => {
                let client = db.get().await?;
                let shown = custom_fields
                    .choice_text(&**client, scope, def, stored)
                    .await?;
                let opts = custom_fields
                    .choice_options(&**client, scope, def, &[&value_str], parent)
                    .await?;
                let editor = Combobox::new(format!("{name}-input"), &name)
                    .value(&value_str)
                    .options(opts)
                    .wrapper_class("mb-0");
                render(&InlineChoice {
                    field,
                    display: Html::text(if shown.is_empty() { "—" } else { &shown }),
                    editor: render(&editor)?,
                })?
            }
            Kind::Choices => {
                let client = db.get().await?;
                let shown = custom_fields
                    .choice_text(&**client, scope, def, stored)
                    .await?;
                let opts = custom_fields
                    .choice_options(&**client, scope, def, &codes, parent)
                    .await?;
                let editor = MultiSelect::new(format!("{name}-input"), &name)
                    .label(&def.label)
                    .in_fact()
                    .options(opts)
                    .values(codes.iter().map(|c| (*c).to_owned()).collect())
                    .wrapper_class("mb-0");
                render(&InlineChoice {
                    field,
                    display: Html::text(if shown.is_empty() { "—" } else { &shown }),
                    editor: render(&editor)?,
                })?
            }
            Kind::Date => {
                field = field.input_type("date");
                if let Ok(d) = value_str.parse::<jiff::civil::Date>() {
                    field = field.display_value(display.render_date(d));
                }
                render(&InlineEdit { field })?
            }
            Kind::LongText => render(&InlineLongText { field, rows: 4 })?,
            Kind::Boolean => {
                let editor = Field::named(&name)
                    .id(format!("{name}-input"))
                    .label(&def.label)
                    .value(&value_str)
                    .kind(InputKind::Switch);
                render(&InlineChoice {
                    field,
                    display: Html::text(match value_str.as_str() {
                        "true" => "Yes",
                        "false" => "No",
                        _ => "—",
                    }),
                    editor: render(&editor)?,
                })?
            }
            Kind::Email => render(&InlineEdit {
                field: field.input_type("email"),
            })?,
            Kind::Phone => render(&InlineEdit {
                field: field.input_type("tel"),
            })?,
            Kind::Link => render(&InlineEdit {
                field: field.input_type("url"),
            })?,
            Kind::Number | Kind::Text => render(&InlineEdit { field })?,
            Kind::Reference => unreachable!("handled above"),
        };
        facts.push((def.label.clone(), name, value_html));
    }
    Ok(facts)
}

pub(super) fn check_pair_from_inline(
    defs: &[Definition],
    field: &str,
    submitted: &str,
) -> Result<(String, Value)> {
    let key = field.strip_prefix("cf_").ok_or(Error::Invalid)?;
    let def = defs.iter().find(|d| d.key == key);
    let label = def.map_or("Field", |d| d.label.as_str());
    let pair = match def.map(|d| d.kind) {
        Some(Kind::Choices) => {
            let codes = match bilibi_custom_fields::codes_value([submitted]) {
                Value::Array(codes) => codes,
                _ => Vec::new(),
            };
            json!({"key": key, "values": codes})
        }
        Some(Kind::Reference) => return Err(Error::Invalid),
        _ => json!({"key": key, "value": submitted}),
    };
    Ok((label.to_owned(), pair))
}
