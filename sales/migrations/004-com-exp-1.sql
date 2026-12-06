-- COM-EXP-1: draft editing, sales returns, incoterms, payment terms,
-- customer price tiers, order shipping metadata and custom fields.

ALTER TABLE commerce_sales_documents
  DROP CONSTRAINT commerce_sales_documents_kind_check;
ALTER TABLE commerce_sales_documents
  ADD CONSTRAINT commerce_sales_documents_kind_check
  CHECK (kind IN ('quotation', 'order', 'delivery', 'return'));

ALTER TABLE commerce_sales_documents
  DROP CONSTRAINT commerce_sales_documents_status_check;
ALTER TABLE commerce_sales_documents
  ADD CONSTRAINT commerce_sales_documents_status_check
  CHECK (status IN ('draft', 'sent', 'accepted', 'rejected', 'expired', 'confirmed', 'shipped', 'delivered', 'received', 'cancelled'));

ALTER TABLE commerce_sales_documents
  ADD COLUMN shipping jsonb NOT NULL DEFAULT '{}'::jsonb,
  ADD COLUMN custom_fields jsonb NOT NULL DEFAULT '{}'::jsonb,
  ADD CONSTRAINT commerce_sales_documents_shipping_object CHECK (jsonb_typeof(shipping) = 'object'),
  ADD CONSTRAINT commerce_sales_documents_custom_fields_object CHECK (jsonb_typeof(custom_fields) = 'object');

CREATE INDEX commerce_sales_documents_custom_fields_idx
  ON commerce_sales_documents USING gin (custom_fields jsonb_path_ops);

CREATE INDEX commerce_sales_return_order
  ON commerce_sales_documents(tenant_id, company_id, ((facts->>'order_id')::bigint))
  WHERE kind = 'return';

CREATE OR REPLACE FUNCTION commerce_sales_keep_snapshot() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF (NEW.id, NEW.tenant_id, NEW.company_id, NEW.kind, NEW.number, NEW.quotation_id)
     IS DISTINCT FROM (OLD.id, OLD.tenant_id, OLD.company_id, OLD.kind, OLD.number, OLD.quotation_id) THEN
    RAISE EXCEPTION 'Commerce document identity is immutable' USING ERRCODE = 'restrict_violation';
  END IF;

  IF (NEW.facts, NEW.custom_fields) IS DISTINCT FROM (OLD.facts, OLD.custom_fields) THEN
    IF NOT (OLD.status = 'draft' AND NEW.status = 'draft' AND OLD.kind IN ('quotation', 'order')) THEN
      RAISE EXCEPTION 'Commerce document facts are immutable' USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;

  IF NEW.shipping IS DISTINCT FROM OLD.shipping THEN
    IF NOT (OLD.kind = 'order' AND OLD.status IN ('draft', 'confirmed') AND NEW.status <> 'cancelled') THEN
      RAISE EXCEPTION 'Commerce order shipping metadata is immutable' USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;

  RETURN NEW;
END $$;

CREATE TABLE commerce_sales_standard_incoterms (
  code varchar(32) PRIMARY KEY,
  description varchar(255) NOT NULL
);

CREATE TABLE commerce_sales_incoterms (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  code varchar(32) NOT NULL,
  description varchar(255) NOT NULL,
  active boolean NOT NULL DEFAULT true,
  revision bigint NOT NULL DEFAULT 1,
  UNIQUE (tenant_id, company_id, code)
);
CREATE INDEX commerce_sales_incoterms_idx
  ON commerce_sales_incoterms(tenant_id, company_id, code);

CREATE TABLE commerce_sales_payment_terms (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  code varchar(50) NOT NULL,
  description varchar(255) NOT NULL,
  rule_kind text NOT NULL CHECK (rule_kind IN ('net_days', 'against_document')),
  net_days integer CHECK (
    (rule_kind = 'net_days' AND net_days IS NOT NULL AND net_days >= 0 AND net_days <= 3650)
    OR (rule_kind = 'against_document' AND net_days IS NULL)
  ),
  active boolean NOT NULL DEFAULT true,
  revision bigint NOT NULL DEFAULT 1,
  UNIQUE (tenant_id, company_id, code)
);
CREATE INDEX commerce_sales_payment_terms_idx
  ON commerce_sales_payment_terms(tenant_id, company_id, code);

CREATE TABLE commerce_sales_customer_groups (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  code varchar(50) NOT NULL,
  name varchar(160) NOT NULL,
  active boolean NOT NULL DEFAULT true,
  revision bigint NOT NULL DEFAULT 1,
  UNIQUE (tenant_id, company_id, code)
);
CREATE INDEX commerce_sales_customer_groups_idx
  ON commerce_sales_customer_groups(tenant_id, company_id, code);

CREATE TABLE commerce_sales_customer_group_members (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  group_id bigint NOT NULL REFERENCES commerce_sales_customer_groups(id) ON DELETE CASCADE,
  customer_kind text NOT NULL CHECK (customer_kind IN ('company', 'person')),
  customer_id bigint NOT NULL,
  customer_code varchar(255) NOT NULL,
  UNIQUE (tenant_id, company_id, group_id, customer_kind, customer_id)
);
CREATE INDEX commerce_sales_customer_group_members_lookup_idx
  ON commerce_sales_customer_group_members(tenant_id, company_id, customer_kind, customer_id);

CREATE TABLE commerce_sales_price_tiers (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  target_kind text NOT NULL CHECK (target_kind IN ('customer', 'group')),
  customer_kind text CHECK (
    (target_kind = 'customer' AND customer_kind IN ('company', 'person'))
    OR (target_kind = 'group' AND customer_kind IS NULL)
  ),
  customer_id bigint CHECK (
    (target_kind = 'customer' AND customer_id IS NOT NULL AND customer_id > 0)
    OR (target_kind = 'group' AND customer_id IS NULL)
  ),
  customer_code varchar(255),
  group_id bigint REFERENCES commerce_sales_customer_groups(id) ON DELETE CASCADE CHECK (
    (target_kind = 'group' AND group_id IS NOT NULL)
    OR (target_kind = 'customer' AND group_id IS NULL)
  ),
  product_id bigint NOT NULL,
  currency_code varchar(3) NOT NULL,
  min_quantity numeric(16, 4) CHECK (min_quantity IS NULL OR min_quantity > 0),
  unit_price numeric(16, 4) NOT NULL CHECK (unit_price >= 0),
  valid_from date,
  valid_to date,
  active boolean NOT NULL DEFAULT true,
  revision bigint NOT NULL DEFAULT 1,
  CHECK (valid_from IS NULL OR valid_to IS NULL OR valid_to >= valid_from)
);
CREATE INDEX commerce_sales_price_tiers_lookup_idx
  ON commerce_sales_price_tiers(tenant_id, company_id, product_id, currency_code, active);
