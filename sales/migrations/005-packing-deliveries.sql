-- Stage supply_chain/warehouse.packing_completed v1 parts per packing list
-- and prevent duplicate deliveries for the same packing list.

CREATE TABLE commerce_sales_packing_intakes (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  packing_list_id bigint NOT NULL CHECK (packing_list_id > 0),
  packing_number text NOT NULL,
  picking_list_id bigint,
  picking_number text,
  sales_order_id bigint NOT NULL CHECK (sales_order_id > 0),
  sales_order_number text NOT NULL DEFAULT '',
  ship_to text NOT NULL DEFAULT '',
  reference text NOT NULL DEFAULT '',
  part_count integer NOT NULL CHECK (part_count > 0),
  parts_received integer NOT NULL DEFAULT 0 CHECK (parts_received >= 0 AND parts_received <= part_count),
  status text NOT NULL DEFAULT 'staging' CHECK (status IN ('staging', 'ready', 'created', 'skipped')),
  delivery_id bigint REFERENCES commerce_sales_documents(id),
  skip_reason text,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (tenant_id, company_id, packing_list_id),
  UNIQUE (id, company_id)
);

CREATE INDEX commerce_sales_packing_intakes_status_idx
  ON commerce_sales_packing_intakes(tenant_id, company_id, status);

CREATE TABLE commerce_sales_packing_parts (
  id bigserial PRIMARY KEY,
  tenant_id bigint NOT NULL,
  company_id bigint NOT NULL,
  intake_id bigint NOT NULL,
  part_index integer NOT NULL CHECK (part_index > 0),
  event_id bigint NOT NULL,
  event_key text NOT NULL,
  source_order_line_number integer CHECK (source_order_line_number IS NULL OR source_order_line_number > 0),
  product_id bigint,
  item_ref text NOT NULL DEFAULT '',
  description text NOT NULL DEFAULT '',
  unit text NOT NULL DEFAULT '',
  lot_code text,
  quantity numeric(16, 4) NOT NULL CHECK (quantity > 0),
  package_facts jsonb NOT NULL DEFAULT '{}'::jsonb CHECK (jsonb_typeof(package_facts) = 'object'),
  created_at timestamptz NOT NULL DEFAULT now(),
  FOREIGN KEY (intake_id, company_id) REFERENCES commerce_sales_packing_intakes(id, company_id) ON DELETE RESTRICT,
  UNIQUE (intake_id, part_index),
  UNIQUE (tenant_id, event_id),
  UNIQUE (tenant_id, event_key)
);

CREATE UNIQUE INDEX commerce_sales_delivery_packing_list
  ON commerce_sales_documents(tenant_id, company_id, ((facts->>'packing_list_id')::bigint))
  WHERE kind = 'delivery' AND facts->>'packing_list_id' IS NOT NULL;
