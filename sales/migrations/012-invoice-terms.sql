-- Capture the terms Finance verifies for this request. Earlier requests have
-- no trustworthy snapshot: the source may have changed while still a draft.
-- Keep their original links and never infer terms from today's document.
ALTER TABLE commerce_sales_documents ADD COLUMN invoice_terms jsonb;
