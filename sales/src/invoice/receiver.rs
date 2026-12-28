use super::{
    services, Contribution, On, Subscriber, FINANCE_RECEIVER, INVOICE_REQUESTED, SUBSCRIBERS,
};
use std::sync::OnceLock;

// Events::subscribers includes receivers switched off for version skew (ADR 46).
// The Finance declaration and the publisher versions are fixed at boot.
pub(crate) fn accepts_requests() -> bool {
    static ACCEPTS: OnceLock<bool> = OnceLock::new();
    let Ok(svc) = services() else {
        return false;
    };
    *ACCEPTS.get_or_init(|| {
        inventory::iter::<Contribution>
            .into_iter()
            .find(|entry| entry.consumer == SUBSCRIBERS && entry.id == FINANCE_RECEIVER)
            .and_then(|entry| entry.get::<Subscriber>().ok())
            .is_some_and(|receiver| {
                compatible(receiver.events, |name| svc.events.event_version(name))
            })
    })
}

fn compatible(events: &[On], version: impl Fn(&str) -> Option<u16>) -> bool {
    events.iter().any(|on| on.event == INVOICE_REQUESTED)
        && events
            .iter()
            .all(|on| version(on.event).is_some_and(|v| on.versions.contains(&v)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invoice_requests_require_a_receiver_that_reads_the_published_version() {
        let old = On {
            event: INVOICE_REQUESTED,
            versions: &[1],
        };
        let current = On {
            event: INVOICE_REQUESTED,
            versions: &[1, 2],
        };
        let other = On {
            event: "commerce/sales.order_confirmed",
            versions: &[2],
        };
        let published = |_: &str| Some(2);
        assert!(!compatible(&[old], published));
        assert!(!compatible(&[other], published));
        assert!(!compatible(std::slice::from_ref(&current), |_| None));
        assert!(compatible(&[current], published));
    }
}
