-- Queued email deliveries for quotations, settled by the quotation mail worker
-- and its ending monitor.
CREATE TABLE commerce_sales_quotation_mail (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  document_id bigint NOT NULL REFERENCES commerce_sales_documents(id),
  recipient text NOT NULL,
  subject text NOT NULL,
  body text NOT NULL,
  status text NOT NULL CHECK (status IN ('queued', 'sending', 'sent', 'failed')),
  requested_by_user_id bigint NOT NULL,
  impersonator_id bigint,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX commerce_sales_quotation_mail_doc_idx
  ON commerce_sales_quotation_mail(tenant_id, company_id, document_id, id DESC);
