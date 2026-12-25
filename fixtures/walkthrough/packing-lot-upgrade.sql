-- psql -X -f packing-lot-upgrade.sql on a disposable PostgreSQL database.
-- Exercise the real migrations, including 011's incorrect intermediate result.
\set ON_ERROR_STOP on
BEGIN;
CREATE SCHEMA packing_lot_upgrade;
SET LOCAL search_path = packing_lot_upgrade;
SET LOCAL plpgsql.check_asserts = on;
CREATE TABLE base_events (
  id bigint PRIMARY KEY, tenant_id bigint, event_key text, publisher text,
  name text, version integer, payload jsonb, erased_at timestamptz
);
\ir ../../sales/migrations/001-sales.sql
\ir ../../sales/migrations/002-deliveries.sql
\ir ../../sales/migrations/003-core-products.sql
\ir ../../sales/migrations/004-com-exp-1.sql
\ir ../../sales/migrations/005-packing-deliveries.sql
\ir ../../sales/migrations/006-quotation-mail.sql
\ir ../../sales/migrations/007-invoice-link.sql
\ir ../../sales/migrations/008-invoice-failure.sql
\ir ../../sales/migrations/009-external-source.sql
\ir ../../sales/migrations/010-retail-counter.sql

-- Two warehouse lots, same 120 characters. The last packed unit only
-- partly fits. The second line was explicitly assigned by staff.
INSERT INTO commerce_sales_documents (id, tenant_id, company_id, kind, number, status, facts)
SELECT n, 1, 2, 'delivery', n, CASE WHEN n IN (2,8) THEN 'shipped' WHEN n IN (3,5,6) THEN 'delivered' ELSE 'draft' END,
       jsonb_build_object('order_id', 55, 'packing_list_id', n, 'lines',
         jsonb_build_array(
           '{"order_line_number":1,"quantity":"1.5"}'::jsonb ||
             CASE WHEN n = 6 THEN jsonb_build_object('lot_code', repeat('界',120),
               'lots', jsonb_build_array(jsonb_build_object('lot_code', repeat('界',120), 'quantity', '1.5')))
               ELSE '{}'::jsonb END,
           '{"order_line_number":2,"quantity":"1","lot_code":"EXPLICIT"}'::jsonb))
FROM generate_series(1, 8) n;

INSERT INTO commerce_sales_packing_intakes
  (id, tenant_id, company_id, packing_list_id, packing_number, sales_order_id,
   part_count, parts_received, status, delivery_id)
SELECT n, 1, 2, n, n::text, 55, 2, 2,
       CASE WHEN n > 8 THEN 'ready' ELSE 'created' END,
       CASE WHEN n < 8 THEN n END
FROM generate_series(1, 13) n;

INSERT INTO commerce_sales_packing_parts
  (tenant_id, company_id, intake_id, part_index, event_id, event_key,
   source_order_line_number, lot_code, quantity)
SELECT 1, 2, n, k, n*10+k, 'pack:'||(n*10+k), 1,
       CASE n WHEN 7 THEN 'SHORT' WHEN 9 THEN repeat('界',255)
              WHEN 8 THEN repeat('界',119)||' ' ELSE repeat('界',120) END, 1
FROM generate_series(1, 13) n CROSS JOIN generate_series(1, 2) k;

UPDATE commerce_sales_packing_parts SET product_id = 77 WHERE intake_id = 8;

INSERT INTO base_events
SELECT event_id, CASE WHEN intake_id = 5 THEN 99 ELSE 1 END, event_key,
       'supply_chain/warehouse', 'supply_chain/warehouse.packing_completed', 1,
       jsonb_build_object('company_id', 2, 'packing_list_id', intake_id, 'sales_order_id', 55,
         'part_index', part_index, 'part_count', 2,
         'line', jsonb_build_object('source_order_line_number', 1, 'product_id', product_id,
           'quantity', CASE WHEN intake_id = 10 THEN '2' ELSE '1.0000' END,
           'lot_code', CASE WHEN intake_id IN (6,9) THEN lot_code
                            WHEN part_index = 1 THEN lot_code||'X' ELSE lot_code||'Y' END))
FROM commerce_sales_packing_parts WHERE intake_id NOT IN (4,7,9);
UPDATE base_events
SET payload = jsonb_set(payload, '{line,lot_code}',
  to_jsonb(U&'\00A0' || (payload #>> '{line,lot_code}') || U&'\2003'))
WHERE id IN (11,12);
UPDATE base_events SET erased_at = now() WHERE id IN (121,122);
UPDATE base_events SET event_key = 'other' WHERE id = 131;
UPDATE base_events SET publisher = 'other' WHERE id = 132;

INSERT INTO commerce_sales_documents (id, tenant_id, company_id, kind, number, status, facts)
VALUES
  (14, 1, 2, 'delivery', 14, 'draft', jsonb_build_object('lines', jsonb_build_array(
    jsonb_build_object('product_id', 88, 'lot_code', repeat('界',120))))),
  (15, 1, 2, 'delivery', 15, 'shipped', jsonb_build_object('lines', jsonb_build_array(
    jsonb_build_object('lots', jsonb_build_array(jsonb_build_object(
      'lot_code', repeat('界',119), 'quantity', '1')))))),
  (16, 1, 3, 'delivery', 16, 'draft', jsonb_build_object('lines', jsonb_build_array(
    jsonb_build_object('product_id', 88, 'lot_code', repeat('界',120)))));

INSERT INTO commerce_sales_documents (id, tenant_id, company_id, kind, number, status, facts)
SELECT n, 1, 2, 'delivery', n, 'draft',
       jsonb_build_object('order_id', 55, 'packing_list_id', n,
         'reference', CASE WHEN n = 18 THEN repeat('x',5000) ELSE '' END,
         'lines', '[{"order_line_number":1,"quantity":"60"}]'::jsonb)
FROM generate_series(17, 18) n;

INSERT INTO commerce_sales_packing_intakes
  (id, tenant_id, company_id, packing_list_id, packing_number, sales_order_id,
   part_count, parts_received, status, delivery_id)
SELECT n, 1, 2, n, n::text, 55, 60, 60, 'created', n
FROM generate_series(17, 18) n;

INSERT INTO commerce_sales_packing_parts
  (tenant_id, company_id, intake_id, part_index, event_id, event_key,
   source_order_line_number, lot_code, quantity)
SELECT 1, 2, n, k, n*100+k, 'pack:'||(n*100+k), 1, repeat('😀',120), 1
FROM generate_series(17, 18) n CROSS JOIN generate_series(1, 60) k;

INSERT INTO base_events
SELECT event_id, 1, event_key, 'supply_chain/warehouse', 'supply_chain/warehouse.packing_completed', 1,
       jsonb_build_object('company_id', 2, 'packing_list_id', intake_id, 'sales_order_id', 55,
         'part_index', part_index, 'part_count', 60,
         'line', jsonb_build_object('source_order_line_number', 1, 'quantity', '1',
           'lot_code', repeat('😀',248)||lpad(part_index::text,2,'0')))
FROM commerce_sales_packing_parts WHERE intake_id IN (17,18);

INSERT INTO commerce_sales_documents (id, tenant_id, company_id, kind, number, status, facts)
VALUES (19, 1, 2, 'delivery', 19, 'draft', jsonb_build_object(
  'order_id', 55, 'packing_list_id', 11, 'lines', jsonb_build_array(
    jsonb_build_object('order_line_number', 1, 'quantity', '1', 'lot_code', repeat('界',120)||'X',
      'lots', jsonb_build_array(jsonb_build_object('lot_code', repeat('界',120)||'X', 'quantity', '1'))),
    jsonb_build_object('order_line_number', 2, 'quantity', '1',
      'lots', jsonb_build_array(jsonb_build_object('lot_code', repeat('界',120), 'quantity', '1'))))));

\ir ../../sales/migrations/011-draft-delivery-lots.sql
DO $$
BEGIN
  ASSERT (SELECT facts #>> '{lines,0,lot_code}' = repeat('界',120)
             AND facts #>> '{lines,0,lots,0,quantity}' = '1.5'
          FROM commerce_sales_documents WHERE id = 1), '011 should reproduce the collision';
END $$;
-- A real installation could have edited these lots after 011.
UPDATE commerce_sales_documents SET revision = revision + 1,
  facts = jsonb_set(facts, '{lines,0}', '{"order_line_number":1,"quantity":"1.5","lot_code":"MANUAL"}')
WHERE id = 2;
UPDATE commerce_sales_documents SET revision = revision + 1,
  facts = jsonb_set(facts, '{lines,0}', facts->'lines'->0 || jsonb_build_object(
    'lot_code', repeat('界',120),
    'lots', jsonb_build_array(jsonb_build_object('lot_code', repeat('界',120), 'quantity', '1.5'))))
WHERE id = 7;
CREATE TEMP TABLE before_repair AS SELECT id, facts, status, revision FROM commerce_sales_documents;

\ir ../../sales/migrations/012-verify-packing-lots.sql
DO $$
DECLARE
  prefix text := repeat('界',120);
BEGIN
  ASSERT (SELECT facts #> '{lines,0,lots}' = jsonb_build_array(
            jsonb_build_object('lot_code', prefix||'X', 'quantity', '1'),
            jsonb_build_object('lot_code', prefix||'Y', 'quantity', '0.5'))
          AND facts #> '{lines,0,lot_code}' IS NULL AND revision = 2
          AND facts #>> '{lines,1,lot_code}' = 'EXPLICIT' AND NOT packing_lot_review
          FROM commerce_sales_documents WHERE id = 1), 'split in part order within reserved quantity';
  ASSERT (SELECT array_agg(id ORDER BY id) = ARRAY[2,3,4,5,7,14,15,18,19]::bigint[]
          FROM commerce_sales_documents WHERE packing_lot_review), 'manual, settled, missing, foreign, copied and oversized allocations';
  ASSERT NOT EXISTS (SELECT FROM commerce_sales_documents d JOIN before_repair b USING (id)
                     WHERE d.id NOT IN (1,8,17) AND (d.facts, d.status, d.revision) IS DISTINCT FROM (b.facts, b.status, b.revision)), 'preserve all other allocations and history';
  ASSERT (SELECT count(*) = 10 FROM commerce_sales_packing_parts
          WHERE intake_id IN (4,5,10,12,13) AND lot_code IS NULL AND legacy_lot_code = prefix),
         'missing, foreign or mismatched evidence must stop intake';
  ASSERT (SELECT count(*) = 2 FROM commerce_sales_packing_parts
          WHERE intake_id = 6 AND lot_code = prefix), 'a genuine 120-character lot is valid';
  ASSERT (SELECT count(*) = 2 FROM commerce_sales_packing_parts
          WHERE intake_id = 9 AND lot_code = repeat('界',255) AND legacy_lot_code IS NULL), 'keep full warehouse codes even without an event';
  ASSERT (SELECT count(DISTINCT lot_code) = 2 FROM commerce_sales_packing_parts
          WHERE intake_id = 11), 'ready intakes recover both lots';
  ASSERT (SELECT facts #>> '{lines,0,lots,1,lot_code}' = repeat('界',119)||' Y'
          AND status = 'shipped' AND NOT packing_lot_review
          FROM commerce_sales_documents WHERE id = 8), 'shipped delivery linked by packing list';
  ASSERT (SELECT jsonb_array_length(facts #> '{lines,0,lots}') = 60
             AND facts #>> '{lines,0,lots,59,lot_code}' = repeat('😀',248)||'60'
             AND NOT packing_lot_review
          FROM commerce_sales_documents WHERE id = 17), 'repair an event that fits above 60000 bytes';
  BEGIN
    UPDATE commerce_sales_packing_parts SET lot_code = prefix||'X'||U&'\00A0' WHERE intake_id = 10;
    RAISE EXCEPTION 'an untrimmed correction must not release a held intake';
  EXCEPTION WHEN check_violation THEN NULL;
  END;
  BEGIN
    UPDATE commerce_sales_packing_parts SET lot_code = '' WHERE intake_id = 10;
    RAISE EXCEPTION 'an empty correction must not release a held intake';
  EXCEPTION WHEN check_violation THEN NULL;
  END;
  ASSERT (SELECT bool_and(legacy_lot_code IS NULL AND lot_code = 'SHORT')
          FROM commerce_sales_packing_parts WHERE intake_id = 7), 'short codes stay untouched';
END $$;
ROLLBACK;
