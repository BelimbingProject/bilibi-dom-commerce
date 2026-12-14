//! Tax code and rate on a quotation or sales order line.
//!
//! Every write that sends lines calls [`code_for_rate`]. A read, and an update
//! that omits `lines`, leaves a stored line as it is, including one saved
//! before this rule.
use bilibi_agent_api::Result;
use rust_decimal::Decimal;

/// Keep `code` when it names a tax, or when there is no tax.
///
/// A blank code or the placeholder `NONE` means no tax code, so the rate must
/// be zero. Commerce has no tax-code catalog: any other code is stored as
/// entered, with the rate the caller sent.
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

#[cfg(test)]
mod tests {
    use super::code_for_rate;
    use bilibi_agent_api::Error;
    use rust_decimal::Decimal;

    fn rate(value: &str) -> Decimal {
        value.parse().expect("rate")
    }

    fn refused(code: Option<String>, value: &str) -> bool {
        matches!(code_for_rate(code, rate(value)), Err(Error::InvalidInput(fields)) if fields["tax_code"][0].contains("tax rate"))
    }

    #[test]
    fn none_or_blank_with_a_positive_rate_is_refused() {
        assert!(refused(None, "6"));
        assert!(refused(Some("NONE".into()), "6"));
        assert!(refused(Some("none".into()), "0.01"));
        assert!(refused(Some("None".into()), "8"));
    }

    #[test]
    fn a_zero_rate_and_a_named_code_are_kept() {
        assert_eq!(
            code_for_rate(Some("NONE".into()), rate("0"))
                .unwrap()
                .as_deref(),
            Some("NONE")
        );
        assert_eq!(code_for_rate(None, rate("0")).unwrap(), None);
        assert_eq!(
            code_for_rate(Some("SST".into()), rate("8"))
                .unwrap()
                .as_deref(),
            Some("SST")
        );
        assert_eq!(
            code_for_rate(Some("ZERO".into()), rate("0"))
                .unwrap()
                .as_deref(),
            Some("ZERO")
        );
    }
}
