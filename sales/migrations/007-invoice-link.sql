-- A quotation or sales order may record that an invoice draft was requested.
-- The Finance document id is filled when Finance returns one. Facts stay immutable.
ALTER TABLE commerce_sales_documents
  ADD COLUMN invoice_draft boolean NOT NULL DEFAULT false,
  ADD COLUMN invoice_document_id bigint;
