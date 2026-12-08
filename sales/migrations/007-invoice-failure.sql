-- A refused Finance draft is remembered so the source can show it and be tried again.
-- invoice_document_id stays unset.
ALTER TABLE commerce_sales_documents
  ADD COLUMN invoice_failure text;
