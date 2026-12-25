-- Retail counter configuration, per-product counter selling defaults, and
-- immutable counter-sale undo link (confirmed document facts remain immutable).

ALTER TABLE commerce_sales_documents
  ADD COLUMN undone_return_id bigint REFERENCES commerce_sales_documents(id);

CREATE TABLE commerce_sales_counter_configs (
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  walk_in_customer_kind text NOT NULL CHECK (walk_in_customer_kind IN ('company', 'person')),
  walk_in_customer_id bigint NOT NULL CHECK (walk_in_customer_id > 0),
  revision bigint NOT NULL DEFAULT 1,
  PRIMARY KEY (tenant_id, company_id)
);

CREATE TABLE commerce_sales_product_rules (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  product_id bigint NOT NULL CHECK (product_id > 0),
  default_tax_code varchar(50),
  quick_pick boolean NOT NULL DEFAULT false,
  revision bigint NOT NULL DEFAULT 1,
  UNIQUE (tenant_id, company_id, product_id)
);

CREATE INDEX commerce_sales_product_rules_company_idx
  ON commerce_sales_product_rules(tenant_id, company_id, quick_pick, product_id);
