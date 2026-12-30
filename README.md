# Commerce

Commerce manages quotations, sales orders and deliveries using shared Core products in Bilibi.

For example, create a Core product with a base unit and a dated selling price. Add it to a quotation for a Core company or person. Mark the quotation as sent, record acceptance, then create and confirm a sales order. With Finance Receivables mounted and direct invoicing enabled, use **Create draft invoice** on the quotation or sales order. If the converted documents share an invoice, **Open invoice** takes you to it from either page. See the [direct invoicing rules](sales/README.md#direct-invoicing) for how Commerce handles requests and matching.

## Build and run

Commerce is a Domain, not a standalone Cargo workspace. Mount a real Git checkout into the Platform:

```sh
git clone https://github.com/BelimbingProject/bilibi.git bilibi
git clone https://github.com/BelimbingProject/bilibi-dom-commerce.git bilibi/apps/domains/commerce
python3 bilibi/scripts/discover-modules.py
```

Run the following commands from the Platform checkout:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
./scripts/build-assets.sh --check
./bilibi start
```

Read the Platform guides at `AGENTS.md`, `apps/AGENTS.md`, `apps/domains/AGENTS.md` and `apps/base/ui/AGENTS.md` before changing Commerce. The Platform owns shared UI components, styles, JavaScript, authentication, permissions, audit and event delivery. This repository has no root Cargo manifest or lockfile. CI mounts it into the Platform revision in `.github/bilibi-revision`.

## Selling

Each kind of record has one list and one detail page under **Commerce**:

| Page | What you can do |
| --- | --- |
| Quotations | Create a draft quotation, edit header and lines in place while in draft, mark it sent, then accept, reject or expire it. A draft can also be recorded as accepted or rejected directly while still valid. |
| Sales orders | Create directly, copy an accepted quotation, ring up walk-in retail sales on the **Counter** tab (`?tab=counter`), or compare net sales and quantities on the **[Sales by item](sales/README.md#sales-by-item)** tab (`?tab=items`); edit draft header, lines and shipping metadata in place, confirm or cancel, and download an 80 mm counter receipt (`/commerce/sales-orders/{id}/receipt.pdf`). |
| Delivery orders | Choose a confirmed sales order (or review drafts raised automatically when warehouse packing completes), save full or partial quantities, then ship and mark delivered, or mark a draft delivered directly. Print an A4 delivery order. |
| Sales returns | Choose a confirmed sales order with delivered quantities, save full or partial return quantities, then receive or cancel. |
| Customer prices | Maintain customer price groups and customer or group product price tiers with optional minimum quantity and validity dates. |
| Incoterms | Maintain the company Incoterms catalog seeded with the standard ICC Incoterms 2020 codes. |
| Payment terms | Maintain company payment terms with a due-date rule (`net_days` or `against_document`). |

The **Counter** tab on **Sales orders** (`/commerce/sales-orders?tab=counter`) rings up walk-in or named counter sales in as few taps as possible on a phone or desktop: tap products or enter an exact product code and press Enter to add it to the basket, toggle tax-inclusive shelf pricing when needed, and charge in one tap with **Cash**, **Card** or **QR** (or open **Cash change and split payment** for cash handed over with live change due or two payment methods). Posting creates and confirms the sales order, creates and delivers its delivery order, serves a private 80 mm PDF receipt (`/commerce/sales-orders/{id}/receipt.pdf`, customisable through `commerce.sales.counter_receipt`), and offers **Undo sale** for eligible sales. Undo records a received sales return and keeps all document numbers in history. Follow the message shown after the undo to complete any refund. Give back the applied cash, refund card payments at the terminal and refund QR payments through the QR provider. If the sale has no recorded tenders, check how the customer paid before refunding. Use **Post counter sale** on the New sales order form to post typed lines as a counter sale. You can also open the order from **Sales orders** and choose **Undo sale**. When no customer is chosen, Commerce uses the company's configured walk-in customer (creating a default `Walk-in customer` Core Person on first counter sale when none is set); if the configured or default walk-in customer is unavailable, choose a customer on the sale or set an active walk-in customer. On `/products/{id}`, the **Counter sale** panel sets per-company default counter tax codes (`commerce.sales.product_rule.save`) when a tax catalogue is mounted.

**Print receipt** opens the PDF in a new tab. Use the PDF viewer’s Print button. Owners and Sales supervisors confirm **Undo sale** before the return is recorded.

**Today** shows the selling company’s paid sales and takings by currency. Cash excludes change. Split payments count as one sale, with each amount under its payment method. On-account sales are excluded. An undo offsets the original payment methods on the company day of the return.

On a sales order, **+ Delivery order** and **+ Sales return** open the form with the issuing company and order filled in. Sales handles orders and deliveries. Creating, receiving or cancelling a return requires sales returns access. A Sales supervisor can handle returns and undo eligible counter sales at any time.

By default, sellers can undo a counter sale they posted within five minutes. Enter a reason on the Counter tab or the order. For another seller’s sale or an older sale, ask a Sales supervisor. In **System Settings**, choose the company and search for **Who can undo a counter sale**. You can change the time limit, let any seller undo any counter sale or reserve undo for supervisors. See [Counter sale undo](sales/README.md#counter-sale-undo).

If Counter shows **Check quantity** or **Check price**, correct the marked line to see the basket total. If checkout asks you to check the updated basket, total or walk-in customer, review the customer, products, quantities, prices and tax shown before trying payment again.

A customer is a Core Company or Person. Choose it by name. Commerce proves that you can use that record and stores its kind and ID, without creating a separate customer identity. The company on the document is the issuing company, not the customer. On the Companies list, a row's actions menu offers **New quotation** and **New sales order**, which open the new form with that company filled in.

Choose a product by name using the shared picker, then enter the quantity. Commerce copies the description and base unit, and fills the unit price from any matching customer or customer-group price tier before falling back to the Core selling price for the selected company, currency and pricing date (today by default). While a line uses that automatic price, later changes to quantity, customer, currency, company or pricing date update the price on both new forms and saved drafts; once you type your own unit price, Commerce leaves it alone (clear it on a new form to use the automatic price again). You can also leave the product unchosen and type the description, quantity, unit and price. A new document's currency starts as the company's base currency, or the tenant's when the company has not chosen one.

When a tax catalogue is mounted, **New quotation** and **New sales order** use the product’s active default counter tax code. Typed lines and products without an active default use the issuing company’s active default. If neither applies, the form uses `NONE` (0%). To override the default, choose a tax code, including `NONE`. If you entered a rate, clear it to use the selected code’s rate. New rows in a saved draft, including rows pasted from a spreadsheet without tax columns, start with the company default. Saved lines keep their tax. On an order, the same defaults apply to **Save draft** and **Post counter sale**. Without a tax catalogue, enter the rate explicitly and use 0% with a blank code or `NONE`. Whether or not a tax catalogue is mounted, the **Prices include tax** switch on the **New sales order** form starts from the company’s **Counter shelf prices include tax** setting and decides whether unit prices on both **Save draft** and **Post counter sale** already contain tax, so both total the same; a sales order copied from a quotation keeps the quotation’s pricing and shows no switch.

Draft quotations and sales orders can be edited (header, lines, terms and custom fields) in place until sent or confirmed; confirmed document facts stay immutable. On new, copied and saved draft quotations and sales orders, staff with margin access see live line and document margins; see [draft margins](sales/README.md#draft-margins). Shipping container and vessel metadata on sales orders remains editable until the order is fully delivered, finished or cancelled. Each accepted quotation can create at most one sales order. Copying it retains the quoted prices and tax, even if the product or selling price has changed, but the customer must still be active and usable; you cannot also enter a customer or lines, and a currency or customer type you enter must match the quotation. A reference (such as the customer's PO number) is kept on the order.

“Sent” records that you sent the quotation yourself; Commerce does not send email. “Accept” and “Reject” record the customer's decision entered by a member of staff. A quotation may be accepted or rejected through its valid-until date. It can be expired after that date, counted where the company is. Expiry is a staff action; there is no scheduled expiry job.

Confirmation freezes the order for the event handoff. Cancellation remains available and publishes a separate status fact so a future consumer can reconcile a cancelled order. Cancelling an order does not reverse an invoice.

An extension loads an open sales order or delivery through an in-code write port. A screen or an agent connection cannot set the source mark or Finished. While that mark is set, the page says where the record came from and that the other system is the master, and it offers no status change, invoice, release, cancel, new delivery, or edit. Finishing the record shows Finished, which is not Cancelled, and publishes no invoice or stock event. A loaded order publishes no order-created event.

Quotations and sales orders opt into `base/custom_fields` (`commerce_sales_quotation` and `commerce_sales_order`) so tenants and Extensions can add fields without modifying Commerce. The repository does not mount itself into a published Bilibi application.

## Where to go next

- [Sales contracts and versioned events](sales/README.md)
- [Bilibi Platform](https://github.com/BelimbingProject/bilibi)

## File length

CI warns about a Rust file over 800 lines that is new or got longer in your pull request. It fails only when the pull request body gives no reason for a listed file.

- Under `## File length` in the pull request body, add one line per listed file: `<path>: keep: <reason>` or `<path>: split: <what was split along which responsibility>`.
- Split by responsibility (one screen, one job), never by line count and never into `part1`/`part2`.
- Run `python3 scripts/file-length-ratchet.py` to see the list locally; it compares your branch with `origin/main`.
- Files under `fixtures/`, `examples/`, `migrations/` and `generated/` are skipped.
- CI runs it as `.github/workflows/file-length.yml`; editing the body re-runs it. The same script is copied unchanged from the Bilibi Platform into every Bilibi repository.

## Rerunning failed PR jobs

The author of an open pull request can comment `/rerun-failed RUN_ID`, replacing
`RUN_ID` with the number in the failed workflow run's URL. The run must be a
pull-request workflow for the PR's current head; GitHub limits reruns to 30 days.
The command reruns the failed jobs and their dependent jobs.
