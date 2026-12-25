//! Live record panel on `/products/{id}` (`EmbedContext::Record { kind: "core/product" }`)
//! for per-company counter pinning and default selling tax code.
use super::{contract_error_message, current_company, posted, render, Pages};
use crate::{
    contributions::PAGES,
    prepare::text,
    product_rules::{self, PRODUCT_RULE_SAVE_OP},
    Sales, MANAGE, VIEW,
};
use askama::Template;
use bilibi_agent_api::page::{Call, PageContracts};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use bilibi_ui::{
    page::{LiveBody, LiveFuture, LiveInput, LiveRequest, LiveState},
    *,
};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

pub(super) struct ProductCounterPanel {
    sales: Arc<Sales>,
    contracts: Arc<PageContracts>,
    panel_id: String,
    product_id: i64,
    company_id: Option<i64>,
    can_manage: bool,
    quick_pick: bool,
    default_tax_code: String,
    tax_codes: Option<Vec<bilibi_ports::TaxCode>>,
    flash: Option<(StatusKind, String)>,
}

#[derive(Template)]
#[template(path = "product_panel.html")]
struct ProductPanelView<'a> {
    panel_id: &'a str,
    flash: FlashMap<'a>,
    pin_toggle: Html,
    can_manage: bool,
    tax_combo: Option<Combobox>,
}

impl ProductCounterPanel {
    pub(super) fn new(p: &Pages, path: &HashMap<String, String>) -> Result<Self> {
        let product_id = params::positive_id(
            path.get("product_id")
                .or_else(|| path.get("id"))
                .map(String::as_str),
        )
        .ok_or(Error::NotFound)?;
        let panel_id = path
            .get("panel")
            .filter(|s| !s.is_empty())
            .cloned()
            .unwrap_or_else(|| "product-panel-commerce-sales-product-counter".to_owned());
        Ok(Self {
            sales: p.sales.clone(),
            contracts: p.contracts.clone(),
            panel_id,
            product_id,
            company_id: None,
            can_manage: false,
            quick_pick: false,
            default_tax_code: String::new(),
            tax_codes: None,
            flash: None,
        })
    }

    pub(super) async fn load(&mut self, db: &mut Db, scope: &Scope) -> Result<()> {
        let co = {
            let client = db.get().await?;
            let allowed = crate::companies::allowed(&**client, scope, VIEW).await?;
            current_company(scope)
                .filter(|id| allowed.iter().any(|c| c.id == *id))
                .or_else(|| allowed.first().map(|c| c.id).filter(|id| *id > 0))
        };
        self.company_id = co;
        let Some(company) = co else {
            self.can_manage = false;
            return Ok(());
        };
        {
            let client = db.get().await?;
            let archived = matches!(
                bilibi_company::require_writable(&**client, scope, company, false).await,
                Err(bilibi_company::WriteError::Archived)
            );
            self.can_manage = !archived
                && crate::companies::holds(&**client, scope, company, MANAGE)
                    .await
                    .is_ok();
            let rule = product_rules::get_product_rule(
                &**client,
                scope.tenant(),
                company,
                self.product_id,
            )
            .await?;
            self.quick_pick = rule.as_ref().is_some_and(|r| r.quick_pick);
            self.default_tax_code = rule.and_then(|r| r.default_tax_code).unwrap_or_default();
        }
        self.tax_codes = self.sales.tax_codes(db, scope, company).await?;
        Ok(())
    }

    pub(super) fn view(&self) -> Result<Html> {
        if self.company_id.is_none() {
            return Ok(Html::EMPTY);
        }
        let mut flash = NO_FLASH;
        if let Some((kind, ref msg)) = self.flash {
            match kind {
                StatusKind::Success => flash.success = msg,
                _ => flash.error = msg,
            }
        }
        let pin_toggle = render(&Toggle {
            on: self.quick_pick,
            label: "Pin to counter",
            id: "product-counter-pin",
            event: "toggle_product_quick_pick",
            name: "",
            value: "",
            disabled: !self.can_manage,
        })?;

        let tax_combo = self.tax_codes.as_ref().map(|codes| {
            let mut choices = vec![Choice::new("Company default", "")];
            for tc in codes {
                let rate = tc.rate.normalize();
                choices.push(
                    Choice::new(format!("{} — {} ({rate}%)", tc.code, tc.name), &tc.code)
                        .detail(&tc.code),
                );
            }
            Combobox::new("product-counter-tax", "form[default_tax_code]")
                .label("Default counter tax code")
                .options(choices)
                .value(self.default_tax_code.clone())
        });

        render(&ProductPanelView {
            panel_id: &self.panel_id,
            flash,
            pin_toggle,
            can_manage: self.can_manage,
            tax_combo,
        })
    }

    async fn handle_event(
        &mut self,
        db: &mut Db,
        scope: &Scope,
        credential: &str,
        v: &Value,
    ) -> Result<()> {
        let event = text(v, "type");
        if event == "clear-flash" {
            self.flash = None;
            return Ok(());
        }
        let Some(company) = self.company_id else {
            return Ok(());
        };
        match event {
            "toggle_product_quick_pick" => {
                let call = Call {
                    scope,
                    credential,
                    service: PAGES,
                    event: "toggle_product_quick_pick",
                    contract: PRODUCT_RULE_SAVE_OP,
                };
                let input = json!({
                    "company_id": company,
                    "product_id": self.product_id,
                    "quick_pick": !self.quick_pick,
                });
                match self.contracts.submit(db, &call, input).await {
                    Ok(_) => self.flash = None,
                    Err(err) => {
                        self.flash = Some((StatusKind::Error, contract_error_message(&err)))
                    }
                }
            }
            "save_product_counter_rule" => {
                let form = posted(v);
                let tax_code = form
                    .get("default_tax_code")
                    .map(|s| s.trim().to_owned())
                    .unwrap_or_default();
                let call = Call {
                    scope,
                    credential,
                    service: PAGES,
                    event: "save_product_counter_rule",
                    contract: PRODUCT_RULE_SAVE_OP,
                };
                let input = json!({
                    "company_id": company,
                    "product_id": self.product_id,
                    "default_tax_code": if tax_code.is_empty() { Value::Null } else { json!(tax_code) },
                });
                match self.contracts.submit(db, &call, input).await {
                    Ok(_) => {
                        self.flash = Some((StatusKind::Success, "Saved.".into()));
                    }
                    Err(err) => {
                        self.flash = Some((StatusKind::Error, contract_error_message(&err)));
                    }
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl LiveState<Scope, Error> for ProductCounterPanel {
    fn update<'a>(&'a mut self, r: LiveRequest<'a, Scope>) -> LiveFuture<'a, Error> {
        Box::pin(async move {
            if let LiveInput::Event(v) = &r.input {
                if self.company_id.is_none() {
                    self.load(r.db, r.scope).await?;
                }
                self.handle_event(r.db, r.scope, r.credential, v).await?;
            }
            self.load(r.db, r.scope).await?;
            Ok(LiveBody {
                html: self.view()?.to_string(),
                ..LiveBody::default()
            })
        })
    }
}
