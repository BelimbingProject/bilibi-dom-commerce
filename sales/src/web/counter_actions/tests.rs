use super::super::{counter::ShelfItem, counter_view::counter_tab};
use super::*;

fn sale() -> CounterState {
    let mut sale = CounterState::new(&Default::default());
    sale.currency_code = "MYR".into();
    for (id, name, price) in [(1, "Apple", 2), (2, "Bread", 10), (3, "Coffee", 100)] {
        sale.shelf.push(ShelfItem {
            id,
            name: name.into(),
            unit: "each".into(),
            unit_price: Some(Decimal::from(price)),
            default_tax_code: None,
            tax_rate: Decimal::ZERO,
        });
        sale.tap_product(id);
    }
    sale
}

#[test]
fn queued_edits_follow_the_rendered_line_after_removal() {
    let mut sale = sale();
    let a = sale.basket[0].key.clone();
    let b = sale.basket[1].key.clone();
    let page = counter_tab(&sale, &[], true, true).unwrap();
    let html = page.as_str();
    assert!(html.contains(&format!("id=\"counter-rm-{a}\"")));
    assert!(html.contains(&format!("id=\"counter-inc-{b}\"")));
    // Separate forms keep a price change from reposting a pre-increment quantity.
    for field in ["qty", "price"] {
        let id = format!("id=\"counter-{field}-form-{b}\"");
        let form = html
            .split_once(&id)
            .unwrap()
            .1
            .split_once("</form>")
            .unwrap()
            .0;
        assert_eq!(form.matches("<input ").count(), 1);
        assert!(form.contains(&format!("name=\"form[{field}_{b}]\"")));
    }

    sale.edit_line("counter_remove_line", &a);
    sale.edit_line("counter_inc_line", &b);
    assert_eq!(sale.total, Decimal::from(120));
    assert_eq!(
        sale.sale_lines(),
        vec![
            json!({"product_id": 2, "quantity": "2"}),
            json!({"product_id": 3, "quantity": "1"}),
        ]
    );
    sale.edit_fields(&posted(&json!({format!("form[price_{b}]"): "12"})));
    sale.recalculate();
    assert_eq!(sale.total, Decimal::from(124));
    sale.edit_fields(&posted(&json!({format!("form[qty_{b}]"): "4"})));
    sale.edit_line("counter_dec_line", &b);
    assert_eq!(sale.basket[0].product_id, 2);
    assert_eq!(sale.basket[0].quantity, Decimal::from(3));
    assert_eq!(sale.basket[1].quantity, Decimal::ONE);
    assert_eq!(sale.total, Decimal::from(136));
    assert_eq!(
        sale.sale_lines()[0],
        json!({"product_id": 2, "quantity": "3", "unit_price": "12"})
    );
}

#[test]
fn retired_keys_cannot_edit_a_repeat_purchase() {
    let mut sale = sale();
    let old = sale.basket[0].key.clone();
    sale.edit_line("counter_dec_line", &old);
    sale.tap_product(1);
    sale.tap_product(1);
    sale.edit_line("counter_inc_line", &old);
    sale.edit_line("counter_remove_line", &old);
    sale.edit_fields(&posted(&json!({
        format!("form[qty_{old}]"): "9",
        format!("form[price_{old}]"): "99"
    })));
    sale.recalculate();
    assert_eq!(sale.basket.len(), 3);
    assert_ne!(sale.basket[2].key, old);
    assert_eq!(sale.basket[2].quantity, Decimal::from(2));
    assert_eq!(sale.total, Decimal::from(114));
}

#[test]
fn payment_buttons_follow_the_displayed_basket_not_quick_cash() {
    let mut sale = sale();
    let shown = sale.payment_version();
    let page = counter_tab(&sale, &[], true, true).unwrap();
    for method in ["cash", "card", "qr", "split"] {
        let button = page
            .as_str()
            .split_once(&format!("id=\"counter-pay-{method}\""))
            .unwrap()
            .1
            .split_once('>')
            .unwrap()
            .0;
        assert!(button.contains(&format!("data-value-version=\"{shown}\"")));
    }
    sale.cash_received = "150".into();
    sale.recalculate();
    assert_eq!(sale.payment_version(), shown);
    sale.basket[1].set_price(Some(Decimal::from(12)), sale.places);
    sale.recalculate();
    assert_ne!(sale.payment_version(), shown);
    assert_eq!(sale.total, Decimal::from(114));
    // Equal totals do not make a different basket safe to charge.
    sale.basket[0].set_price(Some(Decimal::ZERO), sale.places);
    sale.recalculate();
    assert_eq!(sale.total, Decimal::from(112));
    assert_ne!(sale.payment_version(), shown);
}
