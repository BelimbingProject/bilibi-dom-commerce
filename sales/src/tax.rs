//! Tax code and rate validation for quotation and sales order lines.
//!
//! When a `base/ports.tax_codes` provider is mounted, new or tax-changed lines
//! must use an active company tax code (matched case-insensitively and stored
//! with the catalog's canonical code) with its matching rate, or blank/`NONE`
//! with a `0%` rate. Omitting `tax_rate` auto-fills it from the matched code
//! (or `0` for blank/`NONE`). Existing untouched lines retain their stored tax
//! code and rate even if that code is later deactivated.
//!
//! When no provider is mounted, standalone free-text behavior applies unchanged:
//! any code and rate are stored as entered, except blank/`NONE` requires rate 0.
use bilibi_agent_api::Result;
use bilibi_ports::{Ports, TaxCode};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::Value;
use std::{collections::BTreeMap, str::FromStr};

const MAX_LISTED_CODES: usize = 12;

/// How saved lines on an existing document exempt unchanged tax pairs from
/// active-catalog validation.
pub(crate) enum ExistingLines<'a> {
    /// New document: every line is validated.
    None,
    /// Full-list replacement (`update`, `duplicate`): preserves saved
    /// `(tax_code, tax_rate)` pairs 1-for-1 as a multiset so untouched legacy
    /// lines save cleanly while newly added or edited lines are validated.
    Bag(&'a [Value]),
    /// Targeted `patch_lines`: per-line flag telling whether tax fields are
    /// unchanged from the existing line.
    PerLine(Vec<bool>),
}

impl ExistingLines<'_> {
    pub(crate) fn all_preserved(&self, len: usize) -> bool {
        match self {
            Self::PerLine(flags) => flags.len() == len && flags.iter().all(|keep| *keep),
            Self::None | Self::Bag(_) => false,
        }
    }
}

/// Inputs needed by `prepare::resolve_lines` to validate and normalize tax
/// fields against the mounted `base/ports.tax_codes` catalog while preserving
/// untouched legacy lines.
pub(crate) struct TaxContext<'a> {
    pub(crate) ports: &'a Ports,
    pub(crate) existing: ExistingLines<'a>,
}

impl TaxContext<'_> {
    /// Load the company's active tax codes on the caller's open transaction
    /// (ADR 38). The caller MUST have authorized `company_id` before calling.
    pub(crate) async fn load_catalog(
        &self,
        sql: &tokio_postgres::Transaction<'_>,
        scope: &Scope,
        company_id: i64,
        line_count: usize,
    ) -> Result<Option<Vec<TaxCode>>> {
        if line_count == 0
            || self.existing.all_preserved(line_count)
            || !self.ports.tax_codes_available()
        {
            return Ok(None);
        }
        Ok(self.ports.tax_codes(sql, scope, company_id).await?)
    }
}

pub(crate) struct TaxPreservation {
    bag: Option<BTreeMap<(Option<String>, Decimal), usize>>,
    per_line: Option<Vec<bool>>,
}

impl TaxPreservation {
    pub(crate) fn new(existing: ExistingLines<'_>) -> Self {
        match existing {
            ExistingLines::None => Self {
                bag: None,
                per_line: None,
            },
            ExistingLines::Bag(lines) => {
                let mut counts: BTreeMap<(Option<String>, Decimal), usize> = BTreeMap::new();
                for line in lines {
                    if let Some(key) = stored_line_key(line) {
                        *counts.entry(key).or_default() += 1;
                    }
                }
                Self {
                    bag: Some(counts),
                    per_line: None,
                }
            }
            ExistingLines::PerLine(flags) => Self {
                bag: None,
                per_line: Some(flags),
            },
        }
    }

    pub(crate) fn take(
        &mut self,
        index: usize,
        code: Option<&str>,
        supplied_rate: Option<Decimal>,
    ) -> bool {
        if let Some(flags) = &self.per_line {
            return flags.get(index).copied().unwrap_or(false);
        }
        let Some(counts) = &mut self.bag else {
            return false;
        };
        let Some(rate) = supplied_rate else {
            return false;
        };
        let key = pair_key(code, rate);
        if let Some(remaining) = counts.get_mut(&key) {
            if *remaining > 0 {
                *remaining -= 1;
                return true;
            }
        }
        false
    }
}

/// Canonical comparison key for a tax code: blank or `NONE` maps to `None`,
/// other codes map to trimmed ASCII uppercase.
pub(crate) fn code_key(code: Option<&str>) -> Option<String> {
    let trimmed = code?.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("NONE") {
        None
    } else {
        Some(trimmed.to_ascii_uppercase())
    }
}

fn pair_key(code: Option<&str>, rate: Decimal) -> (Option<String>, Decimal) {
    (code_key(code), rate.normalize())
}

fn stored_line_key(line: &Value) -> Option<(Option<String>, Decimal)> {
    let rate_raw = line.get("tax_rate").and_then(Value::as_str)?.trim();
    let rate = Decimal::from_str(rate_raw).ok()?;
    let code = line.get("tax_code").and_then(Value::as_str);
    Some(pair_key(code, rate))
}

/// Parse an optional `tax_rate` field (0 to 100%, up to 4 decimals).
/// Returns `Ok(None)` when omitted, `null`, or blank.
pub(crate) fn parse_optional_rate(source: &Value) -> Result<Option<Decimal>> {
    let Some(raw) = crate::prepare::optional_text(source, "tax_rate", 30)? else {
        return Ok(None);
    };
    let rate = Decimal::from_str(&raw)
        .map_err(|_| bilibi_agent_api::invalid("tax_rate", "Enter a decimal number."))?;
    if rate.scale() > 4 || rate < Decimal::ZERO {
        return Err(bilibi_agent_api::invalid(
            "tax_rate",
            "Enter a nonnegative tax rate with up to four decimals.",
        ));
    }
    if rate > Decimal::from(100) {
        return Err(bilibi_agent_api::invalid(
            "tax_rate",
            "Tax rate must be from 0 to 100 percent.",
        ));
    }
    Ok(Some(rate))
}

/// Keep `code` when it names a tax, or when there is no tax (standalone mode).
pub(crate) fn code_for_rate(code: Option<String>, rate: Decimal) -> Result<Option<String>> {
    let placeholder = code
        .as_deref()
        .is_none_or(|value| value.eq_ignore_ascii_case("NONE"));
    if rate > Decimal::ZERO && placeholder {
        return Err(bilibi_agent_api::invalid(
            "tax_code",
            "Enter a tax code when the tax rate is above zero. NONE or a blank code is only valid when the tax rate is 0.",
        ));
    }
    Ok(code)
}

fn format_active_codes(codes: &[TaxCode]) -> String {
    let mut parts: Vec<String> = codes
        .iter()
        .take(MAX_LISTED_CODES)
        .map(|tc| format!("{} ({}%)", tc.code, tc.rate.normalize()))
        .collect();
    if codes.len() > MAX_LISTED_CODES {
        parts.push(format!("and {} more", codes.len() - MAX_LISTED_CODES));
    }
    parts.join(", ")
}

fn unknown_code_message(code: &str, codes: &[TaxCode]) -> String {
    if codes.is_empty() {
        format!(
            "Unknown tax code '{code}'. This company has no active tax codes set up yet; leave tax code blank or use NONE with a 0% rate."
        )
    } else {
        format!(
            "Unknown tax code '{code}'. Active tax codes for this company: {}, or NONE (0%).",
            format_active_codes(codes)
        )
    }
}

fn placeholder_rate_message(codes: &[TaxCode]) -> String {
    if codes.is_empty() {
        "NONE or a blank tax code is only valid when the tax rate is 0. This company has no active tax codes set up yet.".into()
    } else {
        format!(
            "Enter an active tax code when the tax rate is above zero (active: {}). NONE or a blank code is only valid when the tax rate is 0.",
            format_active_codes(codes)
        )
    }
}

pub(crate) fn default_tax<'a>(
    codes: &'a [TaxCode],
    product: Option<&str>,
    company: Option<&str>,
) -> Option<&'a TaxCode> {
    [product, company]
        .into_iter()
        .filter_map(code_key)
        .find_map(|code| codes.iter().find(|tc| tc.code.eq_ignore_ascii_case(&code)))
}

/// Resolve and validate `(tax_code, tax_rate)` for one line.
pub(crate) fn resolve_line(
    raw_code: Option<String>,
    supplied_rate: Option<Decimal>,
    catalog: Option<&[TaxCode]>,
    preserve: bool,
) -> Result<(Option<String>, Decimal)> {
    if preserve {
        let rate = supplied_rate
            .ok_or_else(|| bilibi_agent_api::invalid("tax_rate", "Enter a tax rate."))?;
        return Ok((raw_code, rate));
    }

    let Some(codes) = catalog else {
        let rate = supplied_rate
            .ok_or_else(|| bilibi_agent_api::invalid("tax_rate", "Enter a tax rate."))?;
        let code = code_for_rate(raw_code, rate)?;
        return Ok((code, rate));
    };

    let Some(code) = raw_code else {
        return match supplied_rate {
            None => Ok((None, Decimal::ZERO)),
            Some(rate) if rate.is_zero() => Ok((None, rate)),
            Some(_) => Err(bilibi_agent_api::invalid(
                "tax_code",
                placeholder_rate_message(codes),
            )),
        };
    };

    if let Some(entry) = codes.iter().find(|tc| tc.code.eq_ignore_ascii_case(&code)) {
        let canonical = Some(entry.code.clone());
        return match supplied_rate {
            None => Ok((canonical, entry.rate.normalize())),
            Some(rate) if rate == entry.rate => Ok((canonical, rate)),
            Some(rate) => Err(bilibi_agent_api::invalid(
                "tax_rate",
                format!(
                    "Tax code {} uses a {}% rate, not {}%.",
                    entry.code,
                    entry.rate.normalize(),
                    rate.normalize()
                ),
            )),
        };
    }

    if code.eq_ignore_ascii_case("NONE") {
        return match supplied_rate {
            None => Ok((Some("NONE".into()), Decimal::ZERO)),
            Some(rate) if rate.is_zero() => Ok((Some("NONE".into()), rate)),
            Some(_) => Err(bilibi_agent_api::invalid(
                "tax_code",
                placeholder_rate_message(codes),
            )),
        };
    }

    Err(bilibi_agent_api::invalid(
        "tax_code",
        unknown_code_message(&code, codes),
    ))
}
