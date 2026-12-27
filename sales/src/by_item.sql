-- Use actual transitions only. Shipping edits and counter undo also write
-- confirmed -> confirmed history. The received return carries its own credit.
WITH zone AS (
    SELECT $3::text::date AS first_day, $4::text::date AS after_last,
           base_company_zone($1, $2) AS name
), bounds AS (
    SELECT z.name AS zone,
           make_timestamptz(
               extract(year FROM z.first_day)::int,
               extract(month FROM z.first_day)::int,
               extract(day FROM z.first_day)::int,
               0, 0, 0::double precision, z.name
           ) AT TIME ZONE 'UTC' AS first_at,
           make_timestamptz(
               extract(year FROM z.after_last)::int,
               extract(month FROM z.after_last)::int,
               extract(day FROM z.after_last)::int,
               0, 0, 0::double precision, z.name
           ) AT TIME ZONE 'UTC' AS after_at
    FROM zone z
), lines AS (
    SELECT ((h.recorded_at AT TIME ZONE 'UTC') AT TIME ZONE b.zone)::date AS day,
           h.id, (line->>'product_id')::bigint AS product_id,
           line->>'product_code' AS code, line->>'description' AS description,
           line->>'unit' AS unit, d.facts->>'currency_code' AS currency,
           CASE d.kind WHEN 'return' THEN -1 ELSE 1 END AS sign,
           (line->>'quantity')::numeric AS qty, (line->>'subtotal')::numeric AS net
    FROM bounds b
    JOIN commerce_sales_history h ON h.tenant_id=$1 AND h.company_id=$2
        AND h.recorded_at >= b.first_at
        AND h.recorded_at < b.after_at
        AND h.to_status IN ('confirmed','received') AND h.from_status IS DISTINCT FROM h.to_status
    JOIN commerce_sales_documents d ON d.tenant_id=h.tenant_id AND d.company_id=h.company_id
        AND d.id=h.document_id AND d.status=h.to_status AND d.external_source IS NULL
    CROSS JOIN LATERAL jsonb_array_elements(d.facts->'lines') line
    WHERE (d.kind='order' AND d.status='confirmed') OR (d.kind='return' AND d.status='received')
), periods AS (
    SELECT product_id, CASE WHEN product_id IS NULL THEN description END AS typed,
           unit, currency,
           CASE WHEN $5 THEN make_date(extract(year FROM day)::int, extract(month FROM day)::int, 1) ELSE day END AS period,
           max(id) AS last_id, (array_agg(description ORDER BY id DESC,description))[1] AS label,
           (array_agg(code ORDER BY id DESC,code))[1] AS code,
           sum(sign*qty) AS quantity, sum(sign*net) AS sales
    FROM lines GROUP BY 1,2,3,4,5
)
SELECT product_id, (array_agg(label ORDER BY last_id DESC))[1] AS description,
       (array_agg(code ORDER BY last_id DESC))[1] AS product_code, unit, currency,
       sum(quantity)::text AS quantity, sum(sales)::text AS sales,
       jsonb_object_agg(period::text,jsonb_build_object('quantity',quantity::text,'sales',sales::text)) AS periods
FROM periods GROUP BY product_id,typed,unit,currency
ORDER BY product_id NULLS LAST,typed,unit,currency LIMIT 51 OFFSET $6
