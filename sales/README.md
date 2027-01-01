# Sales contracts

The `commerce/sales` module owns quotations, sales orders, delivery orders, sales returns, company trade catalogs (Incoterms, payment terms, customer price groups and price tiers) and their status history.

## Sales by item

Open **Sales orders → Sales by item** to compare net sales or quantities for the last seven days. Choose **Monthly** for a calendar year. The company comes from the Orders filter or the current desk. Each row keeps one product, unit and currency together. Lines without a product use their description. Items are listed in a fixed order, products first.

Sales count confirmed orders on the local confirmation date, including counter sales. Received returns reduce sales on the local receipt date. Figures use stored line subtotals before tax and exclude cancelled orders and orders loaded from another system, which carry no order date of their own. They measure orders, not invoices or cash collected.

AI Connect reads the same figures with `commerce.sales.by_item` under `commerce.sales.view`. Supply `company_id` and optionally `end` (YYYY-MM-DD, defaults to today), `monthly` (the year containing that date) and `page` (starts at 1). Each page holds up to 50 items. Follow `has_more` for further pages. Each item has decimal strings for total `sales` and `quantity` and a `periods` map keyed by the dates in `dates`. Missing dates mean zero activity.

## Writes

Browser actions and agents call the same registered safe-write operations. The browser uses `PageContracts`; an agent previews the operation, gets the person's approval, then commits the unchanged input. Every operation authorizes the explicit `company_id` under the sealed scope, locks that company's writable row, validates the facts, and writes through `MutationBoundary`.

| Operation | Required facts beyond `company_id` |
| --- | --- |
| `commerce.sales.quotation.create` | `customer_kind`, `customer_code`, `currency_code`, `valid_until`; optional `contact_id`, `lines` (0–100 in draft), `prices_include_tax` (default false), `reference`, `incoterm_code`, `payment_term_code`, `custom` |
| `commerce.sales.quotation.duplicate` | Source quotation `id` (any status); optional `target_company_id`, `customer_kind` + `customer_id` or `customer_code`, `contact_id` (cleared automatically when customer changes unless provided), `price_on` (defaults to today where the company is), `valid_until` (keeps source when still current, else 30 days ahead), `reference`, `incoterm_code`, `payment_term_code`, `custom`. Creates a new draft quotation with a fresh number, returning `id`, `number` and `record`. |
| `commerce.sales.quotation.update` | `id`, current `revision`; optional header fields (`contact_id`, `reference`, etc.), `lines` (**replaces the entire line list** — omitting an existing line removes it; use `commerce.sales.quotation.patch_lines` to edit individual lines), `incoterm_code`, `payment_term_code`, `custom` (only while `draft`) |
| `commerce.sales.quotation.patch_lines` | `id`, current `revision`, `changes` (1–100 line patches using `action`: `add` with optional 1-based `insert_at`, `update` by 1-based `line_number` preserving omitted fields including `product_id`, or `remove` by 1-based `line_number`), optional `price_on` (only while `draft`) |
| `commerce.sales.quotation.send_email` | `id`; optional `revision`, `to` (defaults to the quotation's linked contact email, or the customer's email), `subject` and `body` (default to the customizable `commerce.sales.quotation_email` wording template). Queues an email with the rendered quotation PDF attached and automatically transitions a `draft` quotation to `sent` (or resends an already-`sent` quotation). Requires 1–100 lines and a non-expired `valid_until`. |
| `commerce.sales.quotation.transition` | `id` (or user-facing `number`, e.g. `"2"` or `"#2"`), current `revision`, `status`; `reason` for rejection. Manual status update only (`draft → sent` marks the quotation sent without sending an email, and a draft quotation can be recorded as `accepted` or `rejected` directly while `valid_until` has not passed; use `commerce.sales.quotation.send_email` to email the customer). |
| `commerce.sales.counter_sale.post` | `lines` (1–100); optional [reviewed-basket checks](#counter-sale-review), `customer_kind` + `customer_code` (omit both to use or auto-create the company walk-in Core Person `Walk-in customer`), `currency_code` (defaults to company or tenant base currency), `prices_include_tax` (defaults to company setting `commerce.sales.prices_include_tax`), `tenders` (required for walk-ins, at most one `cash` payment, `card` or `qr`, with optional `amount`, cash `tendered_amount` for `change_due`, and `reference`), `price_on`, `reference`, `incoterm_code`, `payment_term_code`, `shipping`, `custom`. A line that omits both the `tax_code` key and `tax_rate` uses the product’s active counter tax code, then the active company default (`commerce.sales.default_tax_code`). Retired codes are skipped. If neither default is active, the rate is 0%. An explicit null or `NONE` `tax_code` means 0%. Without a tax-code catalog, a line with no code or rate gets rate 0. Creates and confirms the sales order, creates and delivers its delivery order, records `commerce/sales.counter_sale_posted` v1, and returns `id`, `number`, `receipt_url` (`/commerce/sales-orders/{id}/receipt.pdf`), `tenders`, `change_due`, `order` and `delivery`. |
| `commerce.sales.counter_sale.undo` | `id` or `number` of a confirmed counter sale with no active or received returns. Sellers must supply a nonblank `reason` (up to 500 characters). See [Counter sale undo](#counter-sale-undo). Creates and receives a full sales return (recording `commerce/sales.return_received` v2 per line so Factory restores stock), marks `undone_return_id` on the order while keeping every order, delivery, return and receipt number in history, and records `commerce/sales.counter_sale_undone` v1. |
| `commerce.sales.counter_config.save` | `walk_in_customer_kind` (`company` or `person`) and `walk_in_customer_code` (read with `commerce.sales.counter_config.get`). |
| `commerce.sales.product_rule.save` | `product_id` and nullable `default_tax_code` for the selling company (listed with `commerce.sales.product_rule.list` and edited from the **Counter sale** panel on `/products/{id}`). |
| `commerce.sales.order.create` | Either `quotation_id` (or `quotation_number`, not both) or the same customer, currency and lines as a quotation; no expiry required; optional `prices_include_tax` (default false), `reference`, `incoterm_code`, `payment_term_code`, `shipping`, `custom`. With a quotation, the customer and lines come from it and are checked again, so supplying `customer_code`, `lines`, `external_source`, `external_reference`, `external_on` or `status` is refused, as is a `currency_code`, `customer_kind`, `price_on` or `prices_include_tax` that differs from the quotation. `external_source`, `external_reference`, `external_on` and `status` are refused on this operation. A screen or an agent connection cannot set them. An extension that loads an open order uses the write port `commerce/sales.loaded_order`. |
| `commerce.sales.order.copy_to_quotation` | Source sales order `id` (any status); optional `target_company_id`, `customer_kind` + `customer_id` or `customer_code`, `contact_id`, `price_on` (defaults to today where the company is), `valid_until` (defaults to 30 days ahead), `reference`, `incoterm_code`, `payment_term_code`, `custom`. Creates a new draft quotation with a fresh number, returning `id`, `number` and `record`. |
| `commerce.sales.order.update` | `id`, current `revision`; optional header fields, `lines` (**replaces the entire line list** — omitting an existing line removes it; use `commerce.sales.order.patch_lines` to edit individual lines), `incoterm_code`, `payment_term_code`, `shipping`, `custom` (only while `draft`). Refused when the order was loaded from another system, including while it is still a draft. |
| `commerce.sales.order.patch_lines` | `id`, current `revision`, `changes` (1–100 line patches using `action`: `add` with optional 1-based `insert_at`, `update` by 1-based `line_number` preserving omitted fields including `product_id`, or `remove` by 1-based `line_number`), optional `price_on` (only while `draft`). Refused when the order was loaded from another system, including while it is still a draft. |
| `commerce.sales.order.update_shipping` | `id`, current `revision` and any of `container_type`, `container_count`, `vessel_voyage`, `seal_number`, `port_of_loading`, `port_of_discharge`, `etd`, `eta` (editable on an ordinary `draft` or `confirmed` order until fully delivered). Refused when the order was loaded from another system. On a finished order the refusal says the order is finished, not cancelled. |
| `commerce.sales.order.transition` | `id` (or user-facing `number`, e.g. `"2"` or `"#2"`), current `revision`, `status`; `reason` for cancellation. Refused while the order carries an external source. `finished` is not a status this operation accepts. |
| `commerce.sales.document.invoice` | `id`, current `revision`, `kind` (`quotation` or `order`). See [direct invoicing](#direct-invoicing) for eligibility and shared request handling. |
| `commerce.sales.delivery.create` | `order_id` or `order_number` (not both); optional `reference`, `ship_to` and `lines` with `order_line_number`, decimal `quantity`, and optional `lot_code` (single lot for the full line quantity) or `lots` (`[{lot_code, quantity}]` with positive quantities summing to at most `quantity`; omit both to issue oldest lot first; omit `lines` to deliver all available quantities); optional `packing_list_id`, `packing_number` and `packing_chunk` (`commerce-sales` principal only). Refused when the source order carries an external source. `external_source`, `external_reference` and `external_on` are refused on this operation. A screen or an agent connection cannot set them. An extension uses the write port `commerce/sales.loaded_delivery`, and that delivery has to name an order that was loaded too. |
| `commerce.sales.delivery.update` | `id`, current `revision`, and `lines` (1–100 line lot patches by `line_number` or `order_line_number`, setting `lot_code`, `lots`, or clearing with `lot_code: null` / `lots: []` back to oldest lot first). Only while `draft`; line quantities cannot be changed. Refused while the delivery or the source order carries an external source. |
| `commerce.sales.delivery.transition` | `id` (or user-facing `number`, e.g. `"2"` or `"#2"`), current `revision`, `status` (`shipped`, `delivered` or `cancelled`); `reason` for cancellation. Refused while the delivery or the source order carries an external source. |
| `commerce.sales.return.create` | `order_id` or `order_number` (not both); optional `reference`, `reason` and `lines` with `order_line_number` and decimal `quantity` bounded by `delivered - already_returned`. Omit `lines` to return all returnable quantities. Requires `commerce.sales.returns.manage` for every order. Refused when the source order carries an external source. |
| `commerce.sales.return.transition` | `id` (or user-facing `number`, e.g. `"2"` or `"#2"`), current `revision`, `status` (`received` or `cancelled`); `reason` for cancellation. Both actions require `commerce.sales.returns.manage`. Receiving is refused when the source order carries an external source. |
| `commerce.sales.incoterm.save` / `.set_active` | `code`, `description` (for `save`), `active` (for `set_active`), optional `revision` |
| `commerce.sales.payment_term.create` / `.update` / `.set_active` | `code`, `description`, `rule_kind` (`net_days` or `against_document`), `net_days` (required for `net_days`, null for `against_document`), `id` and `revision` for updates, `active` for `set_active` |
| `commerce.sales.customer_group.create` / `.update` / `.assign` / `.remove_member` | Group `code` and `name`, or `group_id` with `customer_kind` and `customer_code` / `customer_id` |
| `commerce.sales.price_tier.create` / `.update` / `.set_active` | `target_kind` (`customer` or `group`), target customer or `group_id`, `product_id`, `currency_code`, `unit_price`, optional `min_quantity`, `valid_from`, `valid_to`; `id` and `revision` for updates; `active` for `set_active` |

`customer_kind` is `company` or `person`. These are Core record kinds, with the same meaning as Finance receivables. `company_id` is the issuing company you can sell from. A customer, vendor or prospect company you can already see is refused on `company_id`. A company you cannot see keeps the previous refusal, so the answer does not say whether that company exists. A typed line has `description`, `quantity`, `unit`, `unit_price`, optional nullable `tax_code`, and `tax_rate` (optional when a tax-code catalog is mounted, required when standalone). When a `base/ports.tax_codes` provider (such as Finance) is mounted, new or tax-changed lines must use an active code from that company's catalog (matched case-insensitively and normalized to the catalog's canonical code) with its matching rate, or blank/`NONE` with rate 0; omitting `tax_rate` auto-fills the matched code's rate (or 0 for blank/`NONE`). When no provider is mounted, Commerce keeps standalone free-text behavior and stores the code and rate you enter (blank/`NONE` still requires rate 0). Existing untouched lines with legacy or deactivated codes stay readable, saveable (on header-only updates, non-tax `patch_lines` edits, and full-list saves that keep their `(tax_code, tax_rate)` pair), and convertible to orders or duplicates. A product line has a Core `product_id`, `quantity`, optional nullable `tax_code`, and `tax_rate`, and may optionally override `description`, `unit` or `unit_price`. When `unit_price` is omitted, Commerce resolves it from any matching active direct customer price tier, then any active customer-group price tier, then the latest Core selling price on or before `price_on` (defaulting to today where the company is) for the exact selling company and document currency. A missing price refuses the save; zero is valid when stored in a matching tier or Core price, or entered explicitly. New selections and saves call Records with kind `product`, so retired or inaccessible products are refused. The stored line includes all resolved facts, its 1-based `line_number`, and subtotal, tax and total.

Quantities, prices and rates are exact decimal strings with at most four decimal places and values at most 999,999,999; a finer figure is refused, not rounded. A line's `unit_price` can be finer than the currency, so a price per 100 or 1000 is entered per unit: 12.50 per 1000 is `0.0125`. Quantities must be positive; prices and tax may be zero. Rates are percentages from 0 to 100. A draft quotation or sales order may hold 0–100 lines; sending (`draft → sent`) or accepting (`draft → accepted`) a quotation or confirming a sales order (`draft → confirmed`) requires 1–100 lines. Core Currency supplies the currencies (any current one; the used ones come first in the control) and their decimal places: JPY uses zero and KWD uses three. A line's unit price is kept as entered, never rounded, and is written with at least the currency's places (`10` becomes `10.00`). On tax-exclusive lines (`price_includes_tax: false`, the default), the line subtotal is `quantity × unit_price` rounded half away from zero (`Places::line`) and tax is rounded from that subtotal (`Places::tax`). On tax-inclusive lines (the document's `prices_include_tax: true`, which applies to every line; each stored line records it as `price_includes_tax`), the rounded shelf line total `gross = Places::line(quantity, unit_price)` splits via `Places::tax_inclusive(gross, rate)` (`tax = round_money(gross * rate / (100 + rate))`, `subtotal = gross - tax`), so `subtotal + tax_total` always equals the shelf price with no 4-decimal unit-price drift. Sales returns use `Places::rest` against cumulative reserved return amounts so partial or full returns never drift by a cent. A customer price tier's `unit_price` is kept the same way, and a line that takes it uses that exact price. Document totals add the rounded line amounts. Customer price tiers and Core prices must match the selling company and document currency; Commerce performs no conversion. A new document checks its currency with Core Currency on the write transaction, which marks a first use. Existing snapshots remain readable after ISO withdraws a currency.

### Counter sale undo

Choose the company in **System Settings** and open **Who can undo a counter sale**. The Counter tab, the order page and `commerce.sales.counter_sale.undo` use the same rule.

| Choice | Value | What a seller can undo with a reason |
| --- | --- | --- |
| Own sales (recommended) | `own` | Only sales they posted in the last five minutes by default. Set **Counter sale undo time limit (minutes)** to a positive whole number to change this. |
| Any seller, any sale | `any` | Any eligible counter sale in that company, regardless of who posted it or when. |
| Sales supervisors only | `supervisors` | None. Ask a Sales supervisor. |

A seller needs the two posting permissions, `commerce.sales.manage` and `commerce.sales.confirm`. The posting history identifies the person who confirmed the sale, including when an agent posted it for them. Later edits never restart the clock. A direct deny on counter reversal or returns still blocks undo. A seller’s correction receives the full return in the same transaction. It grants no right to create, receive or cancel other returns.

A Sales supervisor holds `commerce.sales.counter.reverse` and `commerce.sales.returns.manage`. Under every choice they can handle returns and undo any eligible counter sale without a time limit. Their reason is optional. Undo requires a confirmed, delivered counter sale with no prior undo or outstanding or received return. A cancelled return does not prevent undo.

Company administrators with `commerce.sales.settings.manage` can use the audited `base.settings_editor.company.list`, `.set` and `.restore` operations. Send `company_id`, the setting `key` and, for Set, a string `value`. The keys are `commerce.sales.counter_undo_policy` and `commerce.sales.counter_undo_minutes`. For example, to allow ten minutes, call `base.settings_editor.company.set` with `{"company_id":1,"key":"commerce.sales.counter_undo_minutes","value":"10"}`.

### Counter sale review

On **New sales order**, choose **Cash**, **Card** or **QR** under **Post counter sale** to record the full total. Choose **On account** to leave a named customer’s balance unpaid. On the **Counter** tab, **Prices include tax** returns to the company setting after payment or **Clear sale**.

Supply `expected_lines` in sale line order along with the reviewed `currency_code` and boolean `prices_include_tax`. Preview compares the reviewed lines with the prepared lines. Commit checks them again against the written order before confirmation. A line mismatch refuses the sale even when the total is unchanged. With tenders, commit also checks that the written total matches the applied payment.

For a walk-in sale, `expected_walk_in` is required with `expected_lines` and can also be supplied on its own. Pass the displayed customer's `kind` and record `id`, or pass null if the default walk-in person still needs to be created. Preview and commit reject a mismatched walk-in customer. Use `expected_walk_in` only when both `customer_kind` and `customer_code` are omitted. See the [operation schema](src/counter_sale.rs) for the input fields.

### Direct invoicing

`commerce.sales.document.invoice` previews the source customer, lines, prices and tax. It requires a valid customer and at least one line and refuses documents that are rejected, expired, cancelled, finished, externally loaded or undone counter sales. The company setting `commerce.sales.invoice_from_document` defaults to allowed. When Finance Receivables is absent or cannot read the current invoice request version, Commerce boots with the header action hidden and the operation refuses with an actionable message.

A commit for a new request saves the billing terms and publishes `commerce/sales.invoice_requested` v2 with key `invoice:{kind}:{id}:{revision}`. After conversion, a pending request on either document reserves the sale. The other document can open the invoice when its customer kind and stable ID, currency, tax, totals and billed lines match the terms saved for the Finance request. Invoices without saved terms stay linked to their source. A mismatch blocks the operation with a notice. Follow that notice or consult the `commerce.sales.quotation` workflow guide.

The Finance v1 callbacks update the requesting document and notify its page and the related quotation or order page over `commerce_sales_invoice`. `finance/receivables.invoice_draft_created` stores `invoice_document_id`. `finance/receivables.invoice_draft_failed` clears the reservation and records a refusal that can be shown on either page before a retry.

### Upgrade notes for agents

- Mount Factory Inventory with the `factory/inventory.sales_line_cost` read port for inventory costs. Reconcile built-in roles and add `commerce.sales.margin.view` to custom sales roles that should see costs. An optional [line cost provider](#draft-margins) can supply a different cost. Without either provider, sales entry still works and reports missing costs.

- For `commerce.sales.counter_sale.post`, send `tenders` for walk-ins even when selecting the walk-in customer explicitly. For example, `"tenders":[{"method":"card"}]` applies the full total to the card. Omit `tenders` only for a sale on account to another customer.
- `commerce.sales.counter_sale.undo` callers must read `original_tenders` in place of `tenders_reversed` in previews and commits. See [Selling](../README.md#selling) for refund instructions.
- `commerce.sales.document.invoice` callers must replace checks for `invoice.status == "draft"`. Use `available` when a request can be made, `requested` while Finance is processing it, and `linked` when `invoice.document_id` and `invoice.path` are available. If Finance refused a request and it can be retried, `invoice.notice` describes the refusal.

## Reads and workflow guide

Agents read saved documents under `commerce.sales.view` using `commerce.sales.quotation.list` / `.get`, `commerce.sales.order.list` / `.get`, `commerce.sales.delivery.list` / `.get`, and `commerce.sales.return.list` / `.get`, and list active company tax codes using `commerce.sales.tax_codes.list` (which authorizes `company_id` before calling `base/ports.tax_codes` and reports `catalog_mounted: true|false` alongside `items`). Each list takes `company_id` plus optional `search`, `status`, `page` and `page_size`. `search` matches the number (with or without `#`), customer code and name, contact name, reference, packing number and sales order number (with or without `#`), and also the structured `external_reference` of a loaded document, so a loaded order is found by it even when it has no composed reference and a delivery or return is found by the sales order it belongs to; `total` counts the same matches. Each `.get` (and each `.transition`) accepts `company_id` plus either `id` or user-facing `number` (e.g. `"2"` or `"#2"`, refusing both or neither) uniquely within `(tenant_id, company_id, kind)`. Each call uses the same work-target check as a write. The person needs the role and a desk at the operating company or All desks. A trading partner cannot issue sales documents. The company's sign-in policy still applies. A company outside that check, including another tenant's company, is refused, and the rows are that tenant's only. The sales pages list the same operating companies through `work_companies`. Each returned record includes `id`, `number`, `code` (the same document number as text), `revision`, `company_id`, `status`, `facts` (lines, totals and contact), `external_source` / `external_reference` / `external_on` when loaded from another system, `undone` / `undone_return_id` / `undone_return_number` on an undone counter sale, and `url` for deep-linking; `.get` also includes `history` (and delivery/return line progress for orders). The document creation operations (`quotation.create`, `quotation.duplicate`, `order.copy_to_quotation`, `order.create`, `delivery.create`, `return.create`) return both the internal `id` and the user-facing document `number` (alongside the full `record` snapshot) so callers report the per-kind document number rather than the shared internal ID, and declare `creates` with their `commerce.sales.*` record kind and `/id` pointer so committed plans emit `created` metadata for `$ref` chaining. The `commerce.sales.quotation` guide documents the quotation, single-plan `$ref` chaining, and invoicing from a quotation, sales order or delivery. There is no guide that tells an agent how to set an external source or Finished.

### Single-plan `$ref` chaining

An agent can chain creation, edits and transitions across quotations, sales orders, deliveries and returns in a single atomic plan using one-based `{"$ref": "N.id"}` placeholders (step `1` is index `0`). `quotation.update`, `quotation.patch_lines`, `quotation.transition` and `quotation.duplicate` accept `id` referencing a `commerce.sales.quotation`; `order.create` accepts `quotation_id` referencing a `commerce.sales.quotation`; `order.update`, `order.patch_lines`, `order.update_shipping`, `order.transition` and `order.copy_to_quotation` accept `id` referencing a `commerce.sales.order`; `delivery.create` and `return.create` accept `order_id` referencing a `commerce.sales.order`; `delivery.update` and `delivery.transition` accept `id` referencing a `commerce.sales.delivery`; `return.transition` accepts `id` referencing a `commerce.sales.return`. Newly created documents start at `revision: 1` in `draft`, and each chained edit or transition increments `revision` by `1` (for example `draft -> sent` takes `revision: 1`, then `sent -> accepted` takes `revision: 2`). Preview validates tracked revision and status transitions without persisting any rows, and commit resolves every `$ref` and saves all steps in one transaction.

Quotations move `draft → sent → accepted | rejected | expired`, and a valid draft can be recorded as `accepted` or `rejected` directly. Sales orders move `draft → confirmed → cancelled`, and drafts may be cancelled. A loaded order or delivery can also be `finished`. Finished is not Cancelled. Lists filter it with `status=finished`. The word on the page is Finished. A status change or edit requires the current revision, so stale browser or agent actions are refused with `record_changed` carrying `current_revision` once tenant scoping and authorization succeed. Status history records creation and each transition with account, impersonator, reason and UTC instant. History and document facts are protected against changes and deletion by database triggers.

## Upgrade notes for agents

The [recommended undo policy](#counter-sale-undo) takes effect for every existing company without a data migration. Existing Sales members and custom roles with both posting permissions gain the five-minute correction on their own sales. Send a reason when acting as a seller. To keep the former restriction, set `commerce.sales.counter_undo_policy` to `supervisors` for each company. People with both supervisor permissions keep their existing authority and can now use the order page after five minutes too. No existing orders, returns or assignments change.

Use a Platform revision with the built-in Sales role (`bilibi_company::SALES_ROLE`, code `sales`) and ordinary-job declarations (`bilibi_authz::ORDINARY_JOBS`). Commerce extends that role. Staff alone has no Commerce rights. Nobody receives a new role automatically. Existing Sales holders gain the Sales permissions below when built-in roles are reconciled. Tenant Owner retains all the listed rights and settings access.

Commerce marks its Sales extension as an ordinary job, so a Tenant Admin or User Editor can manage an account holding only Staff and ordinary jobs (Sales here, once every extension of the job is marked). A protected role, custom role or direct permission keeps the account with the Tenant Owner.

Before rollout, review current Sales holders, copies of Staff, direct grants and denies, teams, pending work and agent access. Check for custom roles named Sales or Sales supervisor, or coded `sales` or `sales_supervisor`. Run the normal production seed (`seed-production`) with Commerce mounted and resolve reported role collisions. In Users, assign the following duties explicitly and check the person's desks. These rights are tenant-wide and every operation still checks the issuing company. A desk alone grants no sales access.

| Who | Assignment |
| --- | --- |
| Quotation, order, delivery and checkout staff | Keep Staff for everyday work and add Sales. It supplies customer editing through Core and `commerce.sales.view`, `commerce.sales.manage`, `commerce.sales.followup.manage`, `commerce.sales.confirm` and `commerce.sales.margin.view`. Confirming and posting counter sales need both manage and confirm. |
| Support | Give `commerce.sales.view` for read-only access without draft costs or margins. |
| Returns clerks | Give `commerce.sales.view` and `commerce.sales.returns.manage` to create, receive and cancel returns on ordinary and counter orders. Receiving restores stock. |
| Sales supervisor | Assign the protected approver job `sales_supervisor`. It grants sales view, returns management and counter reversal. Assign Sales separately if the person also posts orders. |

Check **CX Opportunities** formal quotation handoffs and **Core Companies** new quotation and order actions with the person who uses them. Give their users Sales or the specific `commerce.sales.manage` right plus view for opening documents. Keep the calling application's own permissions. The same applies to extensions that create draft orders, synchronise quotations or load orders and deliveries as the caller. Give readers of sales reports and people following source links from **Factory Production** or **Finance Receivables** sales view access if they need the underlying records. Quotation email runs as the requester and rechecks access. Factory Inventory checks the reader's margin right for line costs. Supply chain Warehouse packing, Finance Receivables and Planning event consumers use separate automation identities. Do not assign Sales to event workers.

Verify a draft margin, confirmation and follow-up as Sales, then check a return and Undo with the designated people. Test the same company with only Staff and verify that sales documents are unavailable. To repeat the role walkthrough, use a fresh disposable database, set `BILIBI_ENV=development`, unset `MAIL_HOST` and create a private empty directory for `BILIBI_MAIL_DIR` before running `cargo run -p bilibi-commerce-walkthrough` from the mounted workspace.

## Draft margins

On a new quotation or sales order, the line margin updates as you enter quantity and price. On a saved or copied draft, check the numbered margins below the worksheet as you edit. The estimate uses the draft's own pricing date, company, quantity, unit, currency and price, including a discount entered as a lower price.

Margin is net sales less cost. A sale of 100 before tax with a cost of 80 earns 20, or **20% of net sales**. The document percentage divides total margin by total net sales. At zero sales the amount still shows and the percentage is undefined. An unknown cost leaves the document margin incomplete. Costs and margins are staff-only estimates. They stay out of document facts, events, previews, PDFs and email.

Sales and Tenant Owner receive `commerce.sales.margin.view`. The page checks this right for the issuing work company separately from sales access. A reader with `commerce.sales.view` and this right can see draft margins without sales write, product price or cost maintenance rights.

### Supply a line cost

Commerce asks Factory Inventory for the product cost through `factory/inventory.sales_line_cost`. To override it, contribute **one** read-only `bilibi_ports::PortProvider` to `bilibi_ports::PORTS` under `<your_module>.sales_line_cost`. Use the supplied client and sealed scope. Check `bilibi_company::authorize_work_target(client, scope, company_id, "commerce.sales.margin.view")` and scope all data to that tenant and company. Each call receives one product line. While a draft page stays open, Commerce keeps each answer for the request it was asked: unchanged lines are not asked again on every draft event, and a line is asked again when its company, product, quantity, unit, pricing date or currency changes. A fresh page starts with no kept answers.

```json
{"company_id":1,"product_id":42,"quantity":"2","unit":"box","price_on":"2026-04-16","currency_code":"USD"}
```

Return an exact positive decimal string per **one requested unit**, in the cost currency. Include the applicable date and a short basis label. For example, multiply the verified material weight per box by the applicable monthly cost per kilogram. Commerce extends the cost by quantity, uses Core Currency's rate on the pricing date and rounds each line to the document currency.

```json
{"unit_cost":"80","currency_code":"MYR","unit":"box","effective_on":"2026-04-01","basis":"Monthly material cost"}
```

Return JSON `null` when the override does not apply and Commerce should ask Factory. Return `{"missing":"No verified weight per box."}` when it applies but cannot calculate a cost. Only `null` allows fallback. An ambiguous override, a failed lookup, a missing rate, a different unit, a future cost or a zero cost leaves the margin incomplete.

## From quotation to delivery

Choose **Mark accepted** when the customer agrees, then **Create sales order**. This opens a draft with the quoted lines and prices. The quotation then links to that order, even if the order was cancelled. The order links back to the quotation.

Choose **Confirm order** on the draft, then **+ Delivery order**. A confirmed sales order links every delivery order opened from it under **Delivery**, alongside the delivery summary. On the delivery, choose **Mark shipped** or go straight to **Mark delivered**. Use the cancellation or rejection section to give a reason.

On **Sales orders**, **Order date** is the creation date in the time zone shown in the top bar. **Pricing date** is still available separately. **Delivery** shows the same progress as the order. Filter by **To deliver** for confirmed orders with any quantity remaining, including goods already shipped, or **Delivered** for fully delivered orders. AI Connect accepts `status: "to_deliver"` and `status: "delivered"` on `commerce.sales.order.list`.

## Delivery orders

Open **Delivery orders**, choose **+ Delivery order**, enter a confirmed sales order number and load the lines. Each line shows ordered, shipped, delivered, remaining and available quantities. The form starts with all available quantities; reduce a quantity for a partial delivery, or leave it blank or enter zero to skip that line. Save the draft, review the change to shipped, then review the change to delivered when the customer receives it, or mark the draft delivered directly when it ships and arrives in one step.

Draft and shipped deliveries reserve quantities. Available means ordered minus every non-cancelled delivery; remaining means ordered minus delivered and finished. A finished delivery counts in those quantities and publishes no stock or invoice event. Cancelling a draft or shipped delivery requires a reason and releases its reservation. Delivered, finished and cancelled records are final. While a delivery or the source order carries an external source, the page and the operations refuse Change status, Release, Cancel, Create draft invoice, + Delivery order and + Sales return. The confirm text for Delivered on an ordinary delivery says that it prepares an invoice. Delivery quantities are immutable: cancel and replace a draft or shipped delivery to correct quantities. Set, change or clear lots on a draft using the `Lot` column or `commerce.sales.delivery.update`. Shipping locks the allocations, including the oldest-first default for unallocated quantities. Marking the delivery delivered publishes those same lines for stock issue. A source order with any non-cancelled delivery cannot be cancelled. This prevents a shipment from losing its confirmed source.

Every write holds the same company lock used by sales orders. Preview and commit both recalculate availability; a concurrent draft, stale revision, duplicate line, unknown source line, nonpositive quantity or quantity above availability is refused before any document, history or event is written. The company, order and every delivery query are scoped to the current tenant and explicit company.

The sales order record shows shipped, delivered, remaining and available quantities per line. These are current read values, not changes to the original order snapshot. Delivery snapshots retain the source order ID, number and revision, customer kind, ID and code, and each original product ID/code, description, unit and ordered quantity. The delivery quantity and 1-based source line number identify the partial delivery precisely. Deliveries have no prices or accounting totals, and do not change stock or invoices.

**Print / PDF** on a quotation (`/commerce/quotations/{id}/pdf`) renders a private PDF from the customizable `commerce.sales.quotation` Base Templates print contract (packaged in English and Bahasa Melayu, customizable per workspace or company under Administration → Customisations). **Send email** (`commerce.sales.quotation.send_email`) renders default email wording from the customizable `commerce.sales.quotation_email` Base Templates contract, attaches the rendered quotation PDF, transitions a `draft` quotation to `sent`, and delivers asynchronously via the `commerce/sales-quotation-mail` Base Queue worker running as the requester (`queue.enqueue_for`), so revoking the requester's access or disabling AI stops pending deliveries and PDF rendering stays within the requester's own visibility. Send frequency is bounded by configurable workspace/global settings (`commerce.sales.quotation_email_actor_per_hour` default 20, `commerce.sales.quotation_email_recipient_per_day` default 3, and `commerce.sales.quotation_email_tenant_per_hour` default 200). **Mark as sent** (`commerce.sales.quotation.transition`) updates the status only without sending an email.

When the server has no PDF engine, or the engine takes too long, the delivery order, quotation and counter receipt PDFs answer with the Platform's plain reason and what an administrator changes (`bilibi_artifacts::Error::into_print_error`), not an internal error.

**Print delivery order** opens the private PDF from the existing action. Base Templates supplies English and Bahasa Melayu A4 layouts, with Letter available through Customisations. The draft captures the issuing identity, recipient and any entered ship-to address with the exact source order, line quantities and units. An absent address is identified on the PDF. The dispatch date comes from the immutable shipped event, dated where the company is (or the delivered event when a draft is marked delivered directly) and remains absent on a draft. Base Artifacts owns offline rendering and rechecks access on publication and read.

### Warehouse packing intake

Commerce subscribes to `supply_chain/warehouse.packing_completed` (version 1) as `commerce/sales.packing_completed` without depending on Supply Chain. Supply Chain stays optional: when unmounted, Commerce works unchanged.

Each packed-line event is staged idempotently per packing list in `commerce_sales_packing_intakes` and `commerce_sales_packing_parts`. Packing lists without a `sales_order_id` or without order-line references are acknowledged without creating a delivery. Once all `part_count` parts arrive for a sales order's packing list, the subscriber hands off to the `commerce/sales/packing-delivery` queue worker running as the `commerce-sales` system principal (grant `commerce-sales` `commerce.sales.manage` and `domain-events` `events.delivery.deliver` on Automation access). The worker aggregates packed quantities and packed `lot_code` allocations per `source_order_line_number`, bounds each line (in `part_index` order) to the order's open available quantity, skips cleanly if the order is cancelled or has zero open quantity, splits oversized packing lists (>100 lots, >100 lines, or >64 KB delivery event payload) across bounded `packing_chunk` drafts in a single transaction, and commits `draft` delivery order(s) through `commerce.sales.delivery.create` recording `packing_list_id`, `packing_number` and per-line `lots`. Staff still review and transition the draft through shipped and delivered (or mark it delivered directly), so Factory stock deduction and Finance invoicing follow the existing path.

#### Check older packing lists for shortened lot codes

New packing intake and delivery writes preserve lot codes up to 255 characters after trimming surrounding whitespace. A nonblank code containing a control character or exceeding that limit is rejected.

The old packing subscriber kept only the first 120 characters. Migration 011 allows codes of up to 127 characters in its backfill, so it can copy a shortened code into a draft delivery. Bind the tenant and company IDs and run this read-only check before migration 011, or after it if it has already run.

```sql
SELECT i.packing_list_id, i.status, i.delivery_id, p.intake_id, p.part_index,
       p.source_order_line_number, p.quantity, p.lot_code, p.event_id, p.event_key
FROM commerce_sales_packing_parts p
JOIN commerce_sales_packing_intakes i
  ON (i.tenant_id, i.company_id, i.id) = (p.tenant_id, p.company_id, p.intake_id)
WHERE p.tenant_id = $1 AND p.company_id = $2 AND char_length(p.lot_code) = 120
ORDER BY p.intake_id, p.part_index;
```

A genuine lot can be exactly 120 characters long. Compare each result with the original warehouse packing event or packing list before dispatch, stock issue or retry. Check any delivery that used the same code and reconcile posted issues by lot. This check does not change records or block posting.

## Record references

Other modules can refer to `commerce.sales.quotation`, `commerce.sales.order`, `commerce.sales.delivery` and `commerce.sales.return` through Base Records, using the record ID as text. Names and links come from the matching Grid declaration. Each owner checks the tenant, document kind, company desk access and `commerce.sales.view` before revealing a record. Quotations (`commerce_sales_quotation`) and sales orders (`commerce_sales_order`) opt into `base/custom_fields`, storing values in `custom_fields` and exposing `cf_<key>` fields through Grid. Core owns the `product` kind and its single Products list and page; Commerce contributes only the company-scoped **Counter sale** embed (`commerce/sales.product-counter`, `EmbedContext::Record { kind: "core/product" }`) on `/products/{id}` for setting default selling tax codes when a tax catalogue is mounted.

Detail pages (`/commerce/quotations/{id}`, `/commerce/sales-orders/{id}`, `/commerce/delivery-orders/{id}`, `/commerce/sales-returns/{id}`) also mount registered `EMBEDS` contributions for `EmbedContext::Record` (`commerce/sales.quotation`, `commerce/sales.order`, `commerce/sales.delivery`, `commerce/sales.return`) admitted for the viewer (`Access`). Contributions with the header action slot (`record.sales_quotation.actions`, `record.sales_order.actions`, `record.sales_delivery.actions`, `record.sales_return.actions`) render in the header actions via `LivePanelAnchor`, and other slots mount below the history section via `LivePanelStack`. A sales order or delivery order carrying an external source does not mount panels in the header action slot; other slots below the history section still mount. Each embed receives `id`, `company_id`, `kind`, `status`, and `panel` in `request.path`.

## Quotations from another Domain

Another Domain can raise a draft quotation inside its own write, for example a sales deal that hands its quote over. It calls the write port `commerce/sales.quotation_create` (Platform `apps/base/ports/README.md`, "A port that writes") and needs no dependency on Commerce: when Commerce is not mounted the caller gets `Unavailable` and carries on.

The port runs `commerce.sales.quotation.create` for the caller's own person, on the caller's transaction. So the person needs `commerce.sales.manage` at the selling company, every rule of that contract applies, the quotation is audited as theirs, and it commits or rolls back with the caller's write.

Request:

| Field | Type | Meaning |
| --- | --- | --- |
| `company_id` | integer | The selling company (the work company the quotation belongs to) |
| `customer_kind` | string | `company` or `person` |
| `customer_id` | integer | The Core record ID of the customer |
| `contact_id` | integer, optional | An active Core person ID to record as the customer contact (must be affiliated with the customer company when `customer_kind` is `company`) |
| `currency_code` | string | ISO 4217 |
| `valid_until` | string | `YYYY-MM-DD`, today or later where the company is |
| `reference` | string, optional | The caller's own number for it, at most 200 characters |
| `lines` | array, 1 to 100 | Each line has `quantity` and a Core `product_id` or a typed `description` and `unit`. See [line input rules](#writes) for tax and unit price. |

Any other field is refused. Decimals are exact strings.

Answer, exactly one of:

- `quotation`: `id`, `number`, `status` (`draft`), `currency_code`, and Commerce's own `subtotal`, `tax_total` and `total` as exact decimal strings. Refer to it as the record `commerce.sales.quotation` with `id` as text.
- `refused`: a list of `{field, message}` the person can correct (a customer that cannot be used, a product with no price, a past date). Nothing was written; show the messages.

Commerce rounds each line to the currency's places, so its subtotal can differ from a caller's own sum by a rounding step. The quotation's figures are Commerce's.

A port error is different from `refused`: the person lacks `commerce.sales.manage` at that company (`Forbidden`), the company cannot be found, or the request has another shape. The caller's write can then no longer commit.

## Sales orders from another Domain or Extension

Use the Base Ports write port `commerce/sales.order_create` when a caller needs to save a new draft sales order and its own records together. Call `Ports::write` with the caller's `MutationTransaction` and `Scope`. The port runs `commerce.sales.order.create`, including its company work access and `commerce.sales.manage` checks, pricing, audit and order-created event. The order and the caller's records commit or roll back together.

| Field | Type | Meaning |
| --- | --- | --- |
| `company_id` | integer | The selling company's Core record ID |
| `customer_kind` | string | `company` or `person` |
| `customer_id` | integer | The customer's Core record ID |
| `currency_code` | string | ISO 4217 currency for the order |
| `delivery_date` | string | Date in `YYYY-MM-DD` format, stored as the order's shipping ETA |
| `lines` | array, 1 to 100 | Each line has `quantity` and a Core `product_id` or a typed `description`, `unit` and `unit_price`. See [line input rules](#writes) for tax. |

Use strings for decimals. A product must be active and selectable. For a product line you can omit its description and unit to use the product's values, and omit its unit price to resolve the price for the chosen selling company, customer and currency on today's date where the company is. Every line is checked before the port writes the order.

The answer is either `{"order_id": 123}` for a newly created draft or `{"refused": [{"field": "...", "message": "..."}]}` for a correctable refusal that writes nothing. Each successful call creates one order and leaves existing orders untouched. Unknown fields or a wrong JSON type produce a port error, as does missing work access. A port error other than `Unavailable` ends the caller's write. `Unavailable` means Commerce is unmounted.

### Upgrade notes

The port is additive. To adopt it, depend on `base/ports`, check `Ports::writable("commerce/sales.order_create")`, and call the port by name within the write that saves the caller's records. Handle `refused` and `Unavailable` before storing the returned ID. Existing callers need no changes.

## Quantities shipped for picking

The read port `commerce/sales.shipped_lines` accepts one company and 1 to 2,000 named order lines. The request below asks about the first line of order 42.

```json
{"company_id":1,"lines":[{"order_id":42,"line_number":1}]}
```

The result is an array. Each entry gives the quantity dispatched for that line on one packing list. A null packing list groups deliveries entered independently. Repeated request keys have no effect. Drafts and cancellations contribute nothing. Shipped, delivered and finished deliveries count once.

```json
[{"order_id":42,"line_number":1,"packing_list_id":7,"quantity":"3.5"}]
```

The port checks the caller’s tenant, work access and Warehouse view, manage picking or confirm pick permission in that company. It runs on the supplied connection or transaction. It grants no access to sales documents and exposes no prices, customer details or addresses. It is available only to modules through Base Ports.

## Loaded orders and deliveries

An extension that brings in orders and deliveries already open in another system calls these write ports on its own transaction. They are not agent operations. No screen sets the source mark or Finished, so an agent connection cannot either. The platform channel setting is not a way to hide that work: the operations are not registered.

| Port | What the caller sends | Answer |
| --- | --- | --- |
| `commerce/sales.loaded_order` | The same fields as `commerce.sales.order.create` (no `quotation_id` or `quotation_number`), plus required `external_source`, `external_reference` and `external_on`. Optional `status: confirmed`, which needs at least one line. | `{id, number, record}`, or `{refused: [{field, message}]}` |
| `commerce/sales.loaded_delivery` | The same fields as `commerce.sales.delivery.create`, plus the three required external fields. The sales order must already carry a source mark. A marked delivery on an ordinary order is refused. | The same shape |
| `commerce/sales.finish_loaded` | `company_id`, current `revision`, `kind` (`order` or `delivery`), and `id` or `number`. An open marked order is `draft` or `confirmed`. An open marked delivery is `draft` or `shipped`. | `{id, number, record}` with status `finished`, or `{refused: [{field, message}]}` |

The caller needs `commerce.sales.manage` at the selling company. A correctable refusal is an answer and writes nothing. Any other port error ends the caller's write.

A marked draft cannot be edited. `order.update`, `order.patch_lines`, `order.update_shipping` and the inline editors on the page are refused, and the database trigger refuses a change to facts or shipping while the source mark is set. A status-only change to `finished` stays legal. Finished is not Cancelled. A loaded create publishes no `order_created` event. Finish publishes none of the invoice or stock events.

## Actions on a company

Commerce registers two Base Records drop targets in `src/web/drops.rs`, so every Companies row offers them in its actions menu to people who hold `commerce.sales.manage`:

| Action | Opens | Commits when saved |
| --- | --- | --- |
| New quotation | Quotations, with the New quotation form open | `commerce.sales.quotation.create` |
| New sales order | Sales orders, with the New sales order form open | `commerce.sales.order.create` |

Each takes one company (`?drop=company:<id>`, or a company dropped on the list) and fills Customer type and Customer code with it. It saves nothing: you still add lines and save, and the create contract checks the customer again. A company you cannot see is refused with the Base Records message. Your own work company is refused at save, as when you type its code. Delivery orders, sales returns and record pages take no drop.

## Events for invoice and stock consumers

Commerce declares these Base event types for downstream consumers. `order_confirmed`, `order_status_changed`, `return_received` and `invoice_requested` are at **version 2**, because their line prices can include tax (`price_includes_tax`); the others are at **version 1**:

- `commerce/sales.invoice_requested`: a draft invoice was requested, carrying `prices_include_tax`, `subtotal`, `tax_total`, `total` and lines with their own `price_includes_tax`, `subtotal`, `tax_total` and `total`.
- `commerce/sales.order_confirmed`: an order moved from draft to confirmed.
- `commerce/sales.order_status_changed`: an order was confirmed or cancelled.
- `commerce/sales.delivery_delivered`: a shipped delivery was marked delivered.
- `commerce/sales.return_received`: a draft sales return order was marked received.
- `commerce/sales.counter_sale_posted`: a counter sale was confirmed and delivered in one step, carrying its order/delivery IDs, customer, totals, `prices_include_tax`, resolved `tenders`, `paid_total` and `change_due`.
- `commerce/sales.counter_sale_undone` records a received sales return for a posted counter sale, including `return_id`, `return_number`, totals and `tenders`. Finance uses this event for the accounting reversal.

Every consumer of `order_confirmed`, `order_status_changed`, `return_received` or `invoice_requested` must accept version 2 before this Commerce revision is mounted. Under ADR 46, a subscription that does not read the published version is switched off: the server starts, but that consumer does nothing for those events. So the consumer updates that accept versions 1 and 2 land first, in this merge order: Finance, Factory, Supply Chain, Planning, then Commerce. Commerce checks the versions declared by `finance/receivables.invoice_requests` before offering or recording a draft invoice request. Existing linked invoices can still be opened. For requests missed before this check, update Finance and replay the missed events for `finance/receivables.invoice_requests` on [Events](/system/events).

A record loaded from another system does not publish `order_created`, `order_confirmed` or `order_status_changed`, even when it is stored as confirmed. Finishing that record does not publish `order_confirmed`, `order_status_changed` or `delivery_delivered`. There is no agent operation that sets the source mark or Finished, and no clear operation.

Publication happens on the document's audited transaction. Refusal or publication failure rolls back the complete write. There is no Finance or Factory dependency, port, SQL reference or invoice write.

Each order event carries one line per part to stay within the Base event payload limits. The subject is `order:<id>` and the idempotency key is `order:<id>:revision:<revision>:<status|confirmed>:line:<line_number>`. The Base event envelope supplies tenant, event type version, actor and event time. The payload includes additive optional fields `incoterm_code`, `payment_term_code`, `payment_term_rule_kind`, `payment_term_net_days`, `shipping` and `custom_fields`:

```json
{
  "company_id": 1,
  "order_id": 42,
  "order_number": "7",
  "revision": 2,
  "order_status": "confirmed",
  "quotation_id": null,
  "customer_kind": "company",
  "customer_id": 15,
  "customer_code": "C001",
  "currency_code": "MYR",
  "incoterm_code": "FOB",
  "payment_term_code": "NET30",
  "payment_term_rule_kind": "net_days",
  "payment_term_net_days": 30,
  "shipping": {},
  "custom_fields": {},
  "subtotal": "10.00",
  "tax_total": "0.00",
  "total": "10.00",
  "part_index": 1,
  "part_count": 1,
  "lines": [{
    "line_number": 1,
    "product_id": null,
    "product_code": null,
    "description": "Service",
    "quantity": "1",
    "unit": "hour",
    "unit_price": "10.00",
    "price_includes_tax": false,
    "tax_code": "ZERO",
    "tax_rate": "0",
    "subtotal": "10.00",
    "tax_total": "0.00",
    "total": "10.00"
  }]
}
```

The example uses arbitrary company data, not built-in defaults. Consumers keep their own types and copy the parts they need. Deduplicate by event identity, collect every part for an order revision, and reconcile later cancellation from the status event. Do not create an invoice once per part.

The delivered event is recorded on the same audited transaction as the delivered status and history. It uses subject `delivery:<id>` and key `delivery:<id>:revision:<revision>:delivered:line:<part_index>`. Each part contains `company_id`, `delivery_id`, `delivery_number`, delivery `revision`, `status`, `order_id`, `order_number`, `order_revision`, `customer_kind`, `customer_id`, `customer_code`, `reference`, `part_index`, `part_count` and one line in `lines`. Each line contains `line_number`, `order_line_number`, `product_id`, `product_code`, `description`, `unit`, `ordered_quantity` and delivered `quantity`, plus additive optional `lots` (`[{lot_code, quantity}]`) and `lot_code` (when one lot covers the full line quantity) whenever lot allocations were packed or chosen on the delivery. Base supplies the version, actor and event instant. Consumers deduplicate event identity and collect every part for the delivery revision. A delivered delivery cannot be cancelled, so there is no reversal event in this slice.

The return received event is recorded on the same audited transaction as the received status and history. It uses subject `return:<id>` and key `return:<id>:revision:<revision>:received:line:<part_index>`. Each part contains `company_id`, `return_id`, `return_number`, return `revision`, `status`, `order_id`, `order_number`, `order_revision`, `customer_kind`, `customer_id`, `customer_code`, `currency_code`, `incoterm_code`, `payment_term_code`, `reference`, `reason`, `subtotal`, `tax_total`, `total`, `part_index`, `part_count` and one line in `lines`. Each line contains `line_number`, `order_line_number`, `product_id`, `product_code`, `description`, `unit`, `ordered_quantity`, `delivered_quantity`, `quantity`, `unit_price`, `price_includes_tax`, `tax_code`, `tax_rate`, `subtotal`, `tax_total` and `total`. A received return cannot be cancelled.

## History of a page

**A person who may edit on a sales page sees its History on the title row. So does anyone who may read the audit log.** [`src/history.rs`](src/history.rs) declares every page. Add a new page there, not an `audit.record-history` panel, which opens to auditors only.

| Page | Who sees it without the audit permission |
| --- | --- |
| Quotation, sales order, delivery order | Sales editors of the document's company |
| Counter sales order | Also a Sales supervisor, who can undo the sale |
| Sales return | People who may handle returns |
| Customer prices, Incoterms, Payment terms | Sales editors of the company shown |

Lists have no History. A document another system is the master of has none either, because nobody can edit it here.

Decide "may edit" as the write does: the permission in the record's company, at a company the person works at. When a write starts recording a new audit kind, add it to the page's declaration.

## Where to go next

- [Domain build and selling guide](../README.md)
- Platform `apps/base/events/README.md` for durable delivery, replay and subscriber contracts.
- Platform `apps/base/agent_api/README.md` for preview and commit.

## Tenant follow-up rules

`commerce/sales.order_created` and `commerce/sales.order_transitioned` are offered as Watchers triggers over `commerce_rule_orders` (`id`, `company_id`, `revision`, `status`, `label`, `total`, `currency`). `commerce.sales.order.follow_up` creates a private Core activity on the confirmed sales order, using `record_id`, `expected_revision`, `assignee_user_id` and `title`. The operation rechecks `commerce.sales.view` and `commerce.sales.followup.manage`, the writable company, current revision and confirmed status under the source locks. It confirms or cancels nothing.

`watchers` holds the two Commerce keys above, `watchers.run.execute` and `core.activity.system.create` as installed, and event delivery (`domain-events`) is on unless withdrawn. The human approving or re-enabling the watcher must also hold `core.activity.manage` with All reach; this does not grant the principal that permission. Draft and approve a watcher through Base Watchers; select the company with a `company_id` condition when its recipient has a desk in only one workplace. The recipient must be active with a desk in the source company. The task is private and no source facts or email are copied. Only repeated execution of the same watcher action for one immutable logical event shares a task; different watchers, separate events and manual requests create independent tasks, including requests made after an earlier task is deleted (Platform `apps/core/activity/README.md`, Follow-up operations).

Run the mounted proof on a fresh disposable database with `DATABASE_URL=… ./fixtures/walkthrough/watchers-followup.sh` from this Domain. The companion Platform example drives Base Watchers, Events and Queue, checks one private task per watcher and event, independent watchers and manual requests, retry after the task commits, and cancellation of a two-line order from one creation event. It refuses stale revisions and a foreign recipient.

`commerce.sales.order.transition` changes the watched order through the same transition contract as the page, using its bound ID and revision and the approved status and reason. The Watchers principal may omit the company; the contract derives it from the order and checks access there. People and agents must provide the company. It records `commerce/sales.order_status_changed` and `commerce/sales.order_transitioned`; Watchers refuses a cycle, including a status-change watcher that cancels an order. Grant `watchers` `commerce.sales.manage` and `commerce.sales.confirm` to use this action; the approving administrator also needs All reach for confirmation.

The two Watchers events each record one compact occurrence per order creation or status transition, alongside the unchanged multipart invoice-consumer events. The former `commerce/sales.order_confirmed` Watchers trigger is replaced by `commerce/sales.order_transitioned`; use a `status = confirmed` condition when only confirmations should match.

## Follow-ups

- take the external mark off at cut-over, if ever needed.
