-- 011 used 128 as the historical limit. The subscriber actually took 120
-- characters AFTER trimming. A space at position 120 can be part of a prefix.
-- Retire the unsafe maintenance function even on sites that already ran 011.
DROP FUNCTION commerce_sales_backfill_packed_delivery_lots();

ALTER TABLE commerce_sales_packing_parts ADD COLUMN legacy_lot_code text;
ALTER TABLE commerce_sales_documents ADD COLUMN packing_lot_review boolean NOT NULL DEFAULT false;

CREATE FUNCTION commerce_sales_trim_lot_code(code text)
RETURNS text LANGUAGE sql IMMUTABLE STRICT AS $$
  SELECT btrim(code, U&'\0009\000A\000B\000C\000D\0020\0085\00A0\1680\2000\2001\2002\2003\2004\2005\2006\2007\2008\2009\200A\2028\2029\202F\205F\3000')
$$;

-- Preserve the evidence. NULL with a legacy code means unknown, never FIFO.
-- New parts already pass the subscriber's full 255-character validation.
WITH candidates AS (
  SELECT p.id, p.tenant_id, p.company_id, p.lot_code,
         commerce_sales_trim_lot_code(e.payload #>> '{line,lot_code}') AS original
  FROM commerce_sales_packing_parts p
  LEFT JOIN commerce_sales_packing_intakes i
    ON (i.tenant_id, i.company_id, i.id) = (p.tenant_id, p.company_id, p.intake_id)
  LEFT JOIN base_events e
    ON e.tenant_id = p.tenant_id AND e.id = p.event_id AND e.event_key = p.event_key
   AND e.erased_at IS NULL AND e.publisher = 'supply_chain/warehouse'
   AND e.name = 'supply_chain/warehouse.packing_completed' AND e.version = 1
   AND e.payload->'company_id' = to_jsonb(p.company_id)
   AND e.payload->'packing_list_id' = to_jsonb(i.packing_list_id)
   AND e.payload->'sales_order_id' = to_jsonb(i.sales_order_id)
   AND e.payload->'part_index' = to_jsonb(p.part_index)
   AND e.payload->'part_count' = to_jsonb(i.part_count)
   AND e.payload #> '{line,source_order_line_number}' = to_jsonb(p.source_order_line_number)
   AND (e.payload #>> '{line,product_id}') IS NOT DISTINCT FROM p.product_id::text
   AND jsonb_typeof(e.payload #> '{line,lot_code}') = 'string'
   AND jsonb_typeof(e.payload #> '{line,quantity}') = 'string'
   AND CASE WHEN e.payload #>> '{line,quantity}' ~ '^[0-9]{1,9}(\.[0-9]{1,4})?$'
            THEN (e.payload #>> '{line,quantity}')::numeric = p.quantity ELSE false END
  WHERE char_length(p.lot_code) = 120
)
UPDATE commerce_sales_packing_parts p
SET legacy_lot_code = c.lot_code,
    lot_code = CASE WHEN char_length(c.original) BETWEEN 120 AND 255
                     AND c.original COLLATE "C" !~ U&'[\0001-\001F\007F-\009F]'
                     AND (c.original = c.lot_code OR left(c.original, 120) = c.lot_code)
                    THEN c.original END
FROM candidates c
WHERE (p.tenant_id, p.company_id, p.id) = (c.tenant_id, c.company_id, c.id);

-- A repair from a warehouse document must fill the code, not replace a
-- held value with a blank that the worker would interpret as unallocated.
ALTER TABLE commerce_sales_packing_parts ADD CONSTRAINT commerce_sales_verified_legacy_lot
  CHECK (legacy_lot_code IS NULL OR lot_code IS NULL OR (
    char_length(lot_code) BETWEEN 120 AND 255 AND lot_code = commerce_sales_trim_lot_code(lot_code)
    AND lot_code COLLATE "C" !~ U&'[\0001-\001F\007F-\009F]'
    AND (lot_code = legacy_lot_code OR left(lot_code, 120) = legacy_lot_code)
  ));

-- Rebuild an allocation from the ordered parts, never by substituting one
-- suffix for an aggregated prefix. Compute 011's result too, so manual
-- allocations can be distinguished from an automatic backfill.
CREATE FUNCTION commerce_sales_upgrade_line_lots(
  tenant bigint, company bigint, intake bigint, order_line integer,
  line_qty numeric, legacy boolean
) RETURNS jsonb LANGUAGE sql STABLE AS $$
  WITH parts AS (
    SELECT part_index, quantity,
           CASE WHEN legacy THEN btrim(coalesce(legacy_lot_code, lot_code))
                ELSE commerce_sales_trim_lot_code(lot_code) END AS code,
           sum(quantity) OVER (ORDER BY part_index) - quantity AS used
    FROM commerce_sales_packing_parts
    WHERE tenant_id = tenant AND company_id = company AND intake_id = intake
      AND source_order_line_number = order_line
  ), lots AS (
    SELECT code, min(part_index) AS first_part, sum(least(quantity, line_qty - used)) AS qty
    FROM parts
    WHERE used < line_qty AND code <> ''
      AND CASE WHEN legacy THEN char_length(code) < 128 AND code !~ '[[:cntrl:]]'
               ELSE code COLLATE "C" !~ U&'[\0001-\001F\007F-\009F]' END
    GROUP BY code
  ), allocation AS (
    SELECT jsonb_agg(jsonb_build_object('lot_code', code, 'quantity', trim_scale(qty)::text)
                     ORDER BY first_part) AS items
    FROM lots
  )
  SELECT CASE
    WHEN (SELECT sum(quantity) FROM parts) < line_qty THEN NULL
    WHEN items IS NULL OR jsonb_array_length(items) > 100 OR (legacy AND octet_length(items::text) > 60000)
      THEN '{}'::jsonb
    WHEN jsonb_array_length(items) = 1 AND (items #>> '{0,quantity}')::numeric = line_qty
      THEN jsonb_build_object('lots', items, 'lot_code', items #>> '{0,lot_code}')
    ELSE jsonb_build_object('lots', items)
  END FROM allocation
$$;

DO $$
DECLARE
  doc record;
  line jsonb;
  lines jsonb;
  order_line integer;
  qty numeric;
  bare_line jsonb;
  expected jsonb;
  repaired jsonb;
  review boolean;
  payload jsonb;
  part_count integer;
  line_position bigint;
  has_legacy boolean;
BEGIN
  FOR doc IN
    WITH delivery_lines AS (
      SELECT d.tenant_id, d.company_id, d.id, d.facts->>'packing_list_id' AS packing_list_id,
             elem AS facts_line, position, elem->>'product_id' AS product_id
      FROM commerce_sales_documents d
      CROSS JOIN LATERAL jsonb_array_elements(
        CASE WHEN jsonb_typeof(d.facts->'lines') = 'array' THEN d.facts->'lines' ELSE '[]'::jsonb END
      ) WITH ORDINALITY AS entries(elem, position)
      WHERE d.kind = 'delivery'
    ), suspect_parts AS (
      SELECT tenant_id, company_id, intake_id, source_order_line_number, product_id,
             commerce_sales_trim_lot_code(legacy_lot_code) AS code
      FROM commerce_sales_packing_parts
      WHERE legacy_lot_code IS NOT NULL AND lot_code IS DISTINCT FROM legacy_lot_code
    ), suspect_choices AS (
      SELECT tenant_id, company_id, product_id::text AS product_id, code FROM suspect_parts
      UNION
      SELECT p.tenant_id, p.company_id, l.product_id, p.code
      FROM suspect_parts p
      JOIN commerce_sales_packing_intakes i
        ON (i.tenant_id, i.company_id, i.id) = (p.tenant_id, p.company_id, p.intake_id)
      JOIN delivery_lines l
        ON (l.tenant_id, l.company_id) = (i.tenant_id, i.company_id)
       AND (l.id = i.delivery_id OR l.packing_list_id = i.packing_list_id::text)
       AND l.facts_line->>'order_line_number' = p.source_order_line_number::text
      WHERE EXISTS (
        SELECT 1 FROM jsonb_array_elements(
          CASE WHEN jsonb_typeof(l.facts_line->'lots') = 'array' THEN l.facts_line->'lots' ELSE '[]'::jsonb END
        ) AS lot
        WHERE commerce_sales_trim_lot_code(lot->>'lot_code') = p.code
      )
    ), copied AS (
      SELECT l.tenant_id, l.company_id, l.id, array_agg(l.position) AS positions
      FROM delivery_lines l
      WHERE EXISTS (
        SELECT 1
        FROM suspect_choices s
        WHERE (s.tenant_id, s.company_id) = (l.tenant_id, l.company_id)
          AND (s.product_id = l.product_id OR coalesce(s.product_id, '') !~ '^[1-9][0-9]*$')
          AND (commerce_sales_trim_lot_code(l.facts_line->>'lot_code') = s.code OR EXISTS (
            SELECT 1 FROM jsonb_array_elements(
              CASE WHEN jsonb_typeof(l.facts_line->'lots') = 'array' THEN l.facts_line->'lots' ELSE '[]'::jsonb END
            ) AS lot
            WHERE commerce_sales_trim_lot_code(lot->>'lot_code') = s.code
          ))
      )
      GROUP BY l.tenant_id, l.company_id, l.id
    ), affected AS (
      SELECT tenant_id, company_id, intake_id,
             bool_or(lot_code IS NULL OR source_order_line_number IS NULL) AS unresolved,
             bool_or(lot_code IS DISTINCT FROM legacy_lot_code) AS changed
      FROM commerce_sales_packing_parts WHERE legacy_lot_code IS NOT NULL
      GROUP BY tenant_id, company_id, intake_id
    ), linked AS (
      SELECT d.id, d.tenant_id, d.company_id,
             i.id AS intake_id, i.sales_order_id, i.packing_list_id, a.unresolved, a.changed,
             count(*) OVER (PARTITION BY i.id) AS chunks,
             count(*) OVER (PARTITION BY d.id) AS links
      FROM commerce_sales_packing_intakes i
      LEFT JOIN affected a
        ON (a.tenant_id, a.company_id, a.intake_id) = (i.tenant_id, i.company_id, i.id)
      JOIN commerce_sales_documents d
        ON d.tenant_id = i.tenant_id AND d.company_id = i.company_id AND d.kind = 'delivery'
       AND (i.delivery_id = d.id OR d.facts->>'packing_list_id' = i.packing_list_id::text)
    )
    SELECT d.id, d.tenant_id, d.company_id, d.status, d.external_source, d.revision, d.number, d.facts,
           l.intake_id, l.sales_order_id, l.packing_list_id, l.unresolved, l.changed,
           l.chunks, l.links, c.positions AS copied_positions
    FROM commerce_sales_documents d
    LEFT JOIN linked l USING (tenant_id, company_id, id)
    LEFT JOIN copied c USING (tenant_id, company_id, id)
    WHERE d.status <> 'cancelled' AND (l.unresolved IS NOT NULL OR c.positions IS NOT NULL)
  LOOP
    -- Chunking started with the full-code subscriber. Never apply the first
    -- part of an intake independently to each chunk.
    IF doc.chunks > 1 AND NOT doc.changed AND NOT doc.unresolved AND doc.links = 1
       AND doc.copied_positions IS NULL
       AND doc.facts->>'packing_list_id' = doc.packing_list_id::text
       AND doc.facts->>'order_id' = doc.sales_order_id::text THEN
      CONTINUE;
    END IF;
    review := doc.intake_id IS NULL OR coalesce(doc.unresolved, false)
           OR doc.chunks <> 1 OR doc.links <> 1 OR doc.facts ? 'packing_chunk'
           OR doc.facts->>'order_id' IS DISTINCT FROM doc.sales_order_id::text
           OR (doc.facts ? 'packing_list_id' AND doc.facts->>'packing_list_id' IS DISTINCT FROM doc.packing_list_id::text)
           OR jsonb_typeof(doc.facts->'lines') IS DISTINCT FROM 'array';
    lines := '[]'::jsonb;
    IF NOT review THEN
      part_count := jsonb_array_length(doc.facts->'lines');
      FOR line, line_position IN
        SELECT elem, position FROM jsonb_array_elements(doc.facts->'lines') WITH ORDINALITY AS entries(elem, position)
        ORDER BY position
      LOOP
        IF coalesce(line->>'order_line_number','') !~ '^[1-9][0-9]{0,8}$'
           OR coalesce(line->>'quantity','') !~ '^[0-9]+(\.[0-9]+)?$' THEN
          review := true;
          EXIT;
        END IF;
        order_line := (line->>'order_line_number')::integer;
        qty := (line->>'quantity')::numeric;
        SELECT EXISTS (
          SELECT 1 FROM commerce_sales_packing_parts
          WHERE tenant_id = doc.tenant_id AND company_id = doc.company_id
            AND intake_id = doc.intake_id AND source_order_line_number = order_line
            AND legacy_lot_code IS NOT NULL
        ) INTO has_legacy;
        IF has_legacy OR line_position = ANY(doc.copied_positions) THEN
          bare_line := line - 'lots' - 'lot_code';
          repaired := commerce_sales_upgrade_line_lots(
            doc.tenant_id, doc.company_id, doc.intake_id, order_line, qty, false);
          IF repaired IS NULL OR repaired = '{}' THEN
            review := true;
            EXIT;
          END IF;
          IF line <> (bare_line || repaired) THEN
            IF NOT has_legacy OR doc.status NOT IN ('draft','shipped') OR doc.external_source IS NOT NULL
               OR doc.revision > (CASE WHEN doc.status = 'draft' THEN 1 ELSE 2 END) THEN
              review := true;
              EXIT;
            END IF;
            expected := commerce_sales_upgrade_line_lots(
              doc.tenant_id, doc.company_id, doc.intake_id, order_line, qty, true);
            IF line <> (bare_line || expected) THEN
              review := true;
              EXIT;
            END IF;
            line := bare_line || repaired;
            payload := jsonb_build_object(
              'company_id', doc.company_id, 'delivery_id', doc.id,
              'delivery_number', doc.number::text, 'revision', 9223372036854775807::bigint,
              'status', 'delivered', 'order_id', doc.facts->'order_id',
              'order_number', doc.facts->'order_number', 'order_revision', doc.facts->'order_revision',
              'customer_kind', doc.facts->'customer_kind', 'customer_id', doc.facts->'customer_id',
              'customer_code', doc.facts->'customer_code', 'reference', doc.facts->'reference',
              'part_index', line_position, 'part_count', part_count,
              'lines', jsonb_build_array(line)
            );
            IF part_count > 100 OR octet_length(
              regexp_replace(payload::text, '("(?:[^"\\]|\\.)*")| ', '\1', 'g')
            ) > 65536 THEN
              review := true;
              EXIT;
            END IF;
          END IF;
        END IF;
        lines := lines || jsonb_build_array(line);
      END LOOP;
    END IF;
    IF review THEN
      UPDATE commerce_sales_documents SET packing_lot_review = true
      WHERE tenant_id = doc.tenant_id AND company_id = doc.company_id AND id = doc.id;
    ELSIF lines <> doc.facts->'lines' THEN
      UPDATE commerce_sales_documents
      SET facts = jsonb_set(facts, '{lines}', lines), revision = revision + 1
      WHERE tenant_id = doc.tenant_id AND company_id = doc.company_id AND id = doc.id;
    END IF;
  END LOOP;
END $$;

DROP FUNCTION commerce_sales_upgrade_line_lots(bigint, bigint, bigint, integer, numeric, boolean);
