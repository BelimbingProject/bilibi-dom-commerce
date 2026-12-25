-- Allow updating lot allocations (and nothing else) on draft or shipped,
-- non-external delivery order lines while keeping delivery quantities and all
-- other snapshot facts immutable; allow multi-chunk deliveries for oversized
-- packing lists; and backfill pending packed deliveries from staged parts.

CREATE OR REPLACE FUNCTION commerce_sales_strip_delivery_lots(doc_facts jsonb)
RETURNS jsonb
LANGUAGE sql
IMMUTABLE
AS $$
  SELECT CASE
    WHEN jsonb_typeof(doc_facts) = 'object' AND jsonb_typeof(doc_facts->'lines') = 'array' THEN
      jsonb_set(
        doc_facts,
        '{lines}',
        COALESCE(
          (
            SELECT jsonb_agg(elem - 'lot_code' - 'lots')
            FROM jsonb_array_elements(doc_facts->'lines') AS elem
          ),
          '[]'::jsonb
        )
      )
    ELSE doc_facts
  END
$$;

CREATE OR REPLACE FUNCTION commerce_sales_keep_snapshot() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
  IF (NEW.id, NEW.tenant_id, NEW.company_id, NEW.kind, NEW.number, NEW.quotation_id)
     IS DISTINCT FROM (OLD.id, OLD.tenant_id, OLD.company_id, OLD.kind, OLD.number, OLD.quotation_id) THEN
    RAISE EXCEPTION 'Commerce document identity is immutable' USING ERRCODE = 'restrict_violation';
  END IF;

  IF (NEW.facts, NEW.custom_fields) IS DISTINCT FROM (OLD.facts, OLD.custom_fields) THEN
    IF OLD.external_source IS NOT NULL THEN
      RAISE EXCEPTION 'Commerce document facts are immutable' USING ERRCODE = 'restrict_violation';
    ELSIF OLD.status = 'draft' AND NEW.status = 'draft' AND OLD.kind IN ('quotation', 'order') THEN
      NULL;
    ELSIF OLD.status IN ('draft', 'shipped')
      AND NEW.status = OLD.status
      AND OLD.kind = 'delivery'
      AND NEW.custom_fields IS NOT DISTINCT FROM OLD.custom_fields
      AND jsonb_typeof(OLD.facts->'lines') = 'array'
      AND jsonb_typeof(NEW.facts->'lines') = 'array'
      AND commerce_sales_strip_delivery_lots(NEW.facts) = commerce_sales_strip_delivery_lots(OLD.facts)
    THEN
      NULL;
    ELSE
      RAISE EXCEPTION 'Commerce document facts are immutable' USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;

  IF NEW.shipping IS DISTINCT FROM OLD.shipping THEN
    IF OLD.external_source IS NOT NULL
       OR NOT (OLD.kind = 'order' AND OLD.status IN ('draft', 'confirmed') AND NEW.status NOT IN ('cancelled', 'finished')) THEN
      RAISE EXCEPTION 'Commerce order shipping metadata is immutable' USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;

  IF OLD.external_source IS DISTINCT FROM NEW.external_source
     OR OLD.external_reference IS DISTINCT FROM NEW.external_reference
     OR OLD.external_on IS DISTINCT FROM NEW.external_on THEN
    RAISE EXCEPTION 'Commerce external source is immutable' USING ERRCODE = 'restrict_violation';
  END IF;

  RETURN NEW;
END $$;

DROP INDEX IF EXISTS commerce_sales_delivery_packing_list;
CREATE UNIQUE INDEX commerce_sales_delivery_packing_list
  ON commerce_sales_documents(
    tenant_id,
    company_id,
    ((facts->>'packing_list_id')::bigint),
    COALESCE((facts->>'packing_chunk')::integer, 1)
  )
  WHERE kind = 'delivery' AND facts->>'packing_list_id' IS NOT NULL;

CREATE OR REPLACE FUNCTION commerce_sales_backfill_packed_delivery_lots()
RETURNS integer
LANGUAGE plpgsql
AS $$
DECLARE
  rec RECORD;
  part_rec RECORD;
  line_elem jsonb;
  updated_line jsonb;
  new_lines jsonb;
  lots_json jsonb;
  order_line_no integer;
  line_qty numeric;
  rem numeric;
  take numeric;
  trimmed_lot text;
  lot_codes text[];
  lot_qtys numeric[];
  pos integer;
  cnt integer;
  changed boolean;
  updated_docs integer := 0;
BEGIN
  FOR rec IN
    SELECT d.id, d.tenant_id, d.company_id, d.facts, linked.intake_id
    FROM commerce_sales_documents d
    JOIN LATERAL (
      SELECT i.id AS intake_id
      FROM commerce_sales_packing_intakes i
      WHERE i.tenant_id = d.tenant_id
        AND i.company_id = d.company_id
        AND (
          i.delivery_id = d.id
          OR (
            i.delivery_id IS NULL
            AND (d.facts->>'packing_list_id') ~ '^[0-9]+$'
            AND (d.facts->>'packing_list_id')::bigint = i.packing_list_id
          )
        )
      ORDER BY (i.delivery_id = d.id) DESC, i.id ASC
      LIMIT 1
    ) linked ON true
    WHERE d.kind = 'delivery'
      AND d.status IN ('draft', 'shipped')
      AND d.external_source IS NULL
      AND jsonb_typeof(d.facts->'lines') = 'array'
  LOOP
    new_lines := '[]'::jsonb;
    changed := false;

    FOR line_elem IN
      SELECT elem FROM jsonb_array_elements(rec.facts->'lines') AS elem
    LOOP
      IF (jsonb_typeof(line_elem->'lots') = 'array' AND jsonb_array_length(line_elem->'lots') > 0)
         OR COALESCE(btrim(line_elem->>'lot_code'), '') <> ''
         OR COALESCE(line_elem->>'order_line_number', '') !~ '^[0-9]+$'
         OR COALESCE(line_elem->>'quantity', '') !~ '^[0-9]+(\.[0-9]+)?$'
      THEN
        new_lines := new_lines || jsonb_build_array(line_elem);
        CONTINUE;
      END IF;

      order_line_no := (line_elem->>'order_line_number')::integer;
      line_qty := (line_elem->>'quantity')::numeric;
      IF line_qty <= 0 THEN
        new_lines := new_lines || jsonb_build_array(line_elem);
        CONTINUE;
      END IF;

      rem := line_qty;
      lot_codes := ARRAY[]::text[];
      lot_qtys := ARRAY[]::numeric[];

      FOR part_rec IN
        SELECT lot_code, quantity
        FROM commerce_sales_packing_parts
        WHERE tenant_id = rec.tenant_id
          AND company_id = rec.company_id
          AND intake_id = rec.intake_id
          AND source_order_line_number = order_line_no
        ORDER BY part_index ASC
      LOOP
        EXIT WHEN rem <= 0;
        take := LEAST(part_rec.quantity, rem);
        IF take <= 0 THEN
          CONTINUE;
        END IF;
        rem := rem - take;

        -- Pre-upgrade packing parts truncated lot_code at 128 characters via
        -- chars().take(128). Only backfill staged codes strictly shorter than
        -- 128 characters so a potentially truncated prefix is never written as
        -- a full lot identifier.
        trimmed_lot := COALESCE(btrim(part_rec.lot_code), '');
        IF char_length(trimmed_lot) BETWEEN 1 AND 127 AND trimmed_lot !~ '[[:cntrl:]]' THEN
          pos := array_position(lot_codes, trimmed_lot);
          IF pos IS NULL THEN
            lot_codes := array_append(lot_codes, trimmed_lot);
            lot_qtys := array_append(lot_qtys, take);
          ELSE
            lot_qtys[pos] := lot_qtys[pos] + take;
          END IF;
        END IF;
      END LOOP;

      cnt := COALESCE(array_length(lot_codes, 1), 0);
      updated_line := line_elem;
      IF cnt BETWEEN 1 AND 100 THEN
        SELECT jsonb_agg(
          jsonb_build_object(
            'lot_code', lot_codes[idx],
            'quantity', trim_scale(lot_qtys[idx])::text
          )
          ORDER BY idx
        )
        INTO lots_json
        FROM generate_subscripts(lot_codes, 1) AS idx;

        IF lots_json IS NOT NULL AND octet_length(lots_json::text) <= 60000 THEN
          updated_line := jsonb_set(line_elem - 'lot_code' - 'lots', '{lots}', lots_json);
          IF cnt = 1 AND lot_qtys[1] = line_qty THEN
            updated_line := jsonb_set(updated_line, '{lot_code}', to_jsonb(lot_codes[1]));
          END IF;
          changed := true;
        END IF;
      END IF;

      new_lines := new_lines || jsonb_build_array(updated_line);
    END LOOP;

    IF changed THEN
      UPDATE commerce_sales_documents
      SET facts = jsonb_set(facts, '{lines}', new_lines)
      WHERE tenant_id = rec.tenant_id
        AND id = rec.id;
      updated_docs := updated_docs + 1;
    END IF;
  END LOOP;

  RETURN updated_docs;
END $$;

SELECT commerce_sales_backfill_packed_delivery_lots();
