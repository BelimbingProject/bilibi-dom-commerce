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
        sale.sale_lines().unwrap(),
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
    assert_eq!(sale.basket[0].quantity(), Some(Decimal::from(3)));
    assert_eq!(sale.basket[1].quantity(), Some(Decimal::ONE));
    assert_eq!(sale.total, Decimal::from(136));
    assert_eq!(
        sale.sale_lines().unwrap()[0],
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
    assert_eq!(sale.basket[2].quantity(), Some(Decimal::from(2)));
    assert_eq!(sale.total, Decimal::from(114));
}

#[test]
fn trailing_zero_edits_use_the_same_amounts_for_display_and_checkout() {
    let mut sale = sale();
    let bread = sale.basket[1].key.clone();
    sale.edit_fields(&posted(&json!({format!("form[qty_{bread}]"): "2.00000"})));
    sale.recalculate();
    assert_eq!(sale.total, Decimal::from(122));
    assert_eq!(sale.sale_lines().unwrap()[1]["quantity"], "2");

    sale.edit_fields(&posted(
        &json!({format!("form[price_{bread}]"): "10.12500"}),
    ));
    sale.recalculate();
    assert_eq!(sale.total, Decimal::new(12_225, 2));
    assert_eq!(sale.sale_lines().unwrap()[1]["unit_price"], "10.125");
    assert_eq!(sale.payment("cash").unwrap().0[0]["amount"], "122.25");

    for (field, invalid) in [
        ("qty", "1000000000"),
        ("qty", "0"),
        ("qty", "2.00001"),
        ("qty", "0000000000000000000000000000001"),
        ("price", "-1"),
        ("price", "1000000000"),
        ("price", "10.00001"),
        ("price", "0000000000000000000000000000001"),
    ] {
        let mut form = posted(&json!({
            format!("form[qty_{bread}]"): "2",
            format!("form[price_{bread}]"): "10",
        }));
        form.insert(format!("{field}_{bread}"), invalid.into());
        sale.edit_fields(&form);
        sale.recalculate();
        assert_eq!(sale.total, Decimal::from(102), "{field}: {invalid}");
        assert!(sale.sale_lines().is_err(), "{field}: {invalid}");
    }
}

#[test]
fn change_is_shown_only_for_valid_checkout_tenders() {
    let mut sale = sale();
    for index in [2, 0] {
        let key = sale.basket[index].key.clone();
        sale.edit_line("counter_remove_line", &key);
    }
    sale.cash_received = "20.00".into();
    assert_eq!(sale.change_preview(), Some(Decimal::from(10)));
    assert!(sale.payment("card").is_err());

    for (first, second, change) in [("cash", "card", 14), ("qr", "cash", 16)] {
        sale.first_method = first.into();
        sale.split_method = second.into();
        sale.split_amount = "4.00".into();
        assert_eq!(sale.change_preview(), Some(Decimal::from(change)));
        assert!(sale.payment("split").is_ok());
        assert!(sale.payment("cash").is_err());
    }

    for (first, second, split, cash) in [
        ("cash", "card", "10.005", "20.00"),
        ("cash", "card", "10.00", "20.00"),
        ("cash", "card", "", "20.00"),
        ("cash", "", "4.00", "20.00"),
        ("cash", "card", "4.00", "5.00"),
        ("cash", "card", "4.00", "20.005"),
        ("cash", "card", "4.00", "1000000000"),
        ("invalid", "cash", "4.00", "20.00"),
        ("cash", "invalid", "4.00", "20.00"),
        ("qr", "card", "4.00", "20.00"),
    ] {
        sale.first_method = first.into();
        sale.split_method = second.into();
        sale.split_amount = split.into();
        sale.cash_received = cash.into();
        assert_eq!(
            sale.change_preview(),
            None,
            "{first}/{second}: {split}, {cash}"
        );
        assert!(sale.payment("split").is_err());
    }
}

#[test]
fn refreshed_prices_and_tax_change_the_payable_basket() {
    let mut sale = sale();
    for index in [2, 0] {
        let key = sale.basket[index].key.clone();
        sale.edit_line("counter_remove_line", &key);
    }
    let bread = sale.basket[0].key.clone();
    sale.edit_fields(&posted(&json!({format!("form[qty_{bread}]"): "2.00000"})));
    sale.cash_received = "30.00".into();
    sale.recalculate();
    assert_eq!(sale.change_preview(), Some(Decimal::from(10)));

    let facts = json!({
        "lines": [{
            "unit_price": "10.00", "tax_code": "SST6", "tax_rate": "6", "total": "21.20"
        }],
        "subtotal": "20.00", "tax_total": "1.20", "total": "21.20"
    });
    assert!(sale.apply_prices(&facts).unwrap());
    assert_eq!(sale.change_preview(), Some(Decimal::new(880, 2)));
    assert_eq!(sale.payment("cash").unwrap().0[0]["amount"], "21.20");
    assert_eq!(
        sale.sale_lines().unwrap(),
        vec![json!({"product_id": 2, "quantity": "2"})]
    );
    assert!(!sale.apply_prices(&facts).unwrap());

    sale.edit_fields(&posted(
        &json!({format!("form[price_{bread}]"): "11.00000"}),
    ));
    sale.recalculate();
    let facts = json!({
        "lines": [{
            "unit_price": "11.00", "tax_code": "SST7", "tax_rate": "7", "total": "23.54"
        }],
        "subtotal": "22.00", "tax_total": "1.54", "total": "23.54"
    });
    assert!(sale.apply_prices(&facts).unwrap());
    assert_eq!(sale.basket[0].price_input, "11.00000");
    assert_eq!(sale.change_preview(), Some(Decimal::new(646, 2)));
    assert_eq!(
        sale.sale_lines().unwrap(),
        vec![json!({"product_id": 2, "quantity": "2", "unit_price": "11"})]
    );
}

#[test]
fn single_payment_buttons_require_their_exact_keys() {
    let sale = sale();
    for mode in ["cash", "card", "qr"] {
        assert_eq!(sale.payment(mode).unwrap().0[0]["method"], mode);
    }
    for mode in ["CASH", "Card", " QR", "cash ", ""] {
        assert!(sale.payment(mode).is_err(), "{mode:?}");
    }
}
