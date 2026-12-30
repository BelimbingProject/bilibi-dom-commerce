-- Use the same local transition dates and indexed history range as Sales by item.
-- A later-day Undo takes money out on the return day, even for an older sale.
WITH today AS (
    SELECT base_company_today($1, $2) AS day, base_company_zone($1, $2) AS zone
), bounds AS (
    SELECT make_timestamptz(
               extract(year FROM day)::int,
               extract(month FROM day)::int,
               extract(day FROM day)::int,
               0, 0, 0::double precision, zone
           ) AT TIME ZONE 'UTC' AS first_at,
           make_timestamptz(
               extract(year FROM (day + 1))::int,
               extract(month FROM (day + 1))::int,
               extract(day FROM (day + 1))::int,
               0, 0, 0::double precision, zone
           ) AT TIME ZONE 'UTC' AS after_at
    FROM today
), movements AS (
    SELECT o.id, o.facts, o.undone_return_id, d.kind = 'order' AS sale
    FROM bounds b
    JOIN commerce_sales_history h ON h.tenant_id=$1 AND h.company_id=$2
        AND h.recorded_at >= b.first_at
        AND h.recorded_at < b.after_at
        AND h.to_status IN ('confirmed','received') AND h.from_status IS DISTINCT FROM h.to_status
    JOIN commerce_sales_documents d ON d.tenant_id=h.tenant_id AND d.company_id=h.company_id
        AND d.id=h.document_id AND d.status=h.to_status AND d.kind IN ('order','return')
    JOIN commerce_sales_documents o ON o.tenant_id=d.tenant_id AND o.company_id=d.company_id
        AND o.id=CASE WHEN d.kind='order' THEN d.id ELSE (d.facts->>'order_id')::bigint END
        AND (d.kind='order' OR o.undone_return_id=d.id)
    WHERE o.kind='order' AND o.facts->>'counter_sale'='true'
), amounts AS (
    -- amount is the applied amount, already net of cash change.
    SELECT id, facts->>'currency_code' AS currency, sale AND undone_return_id IS NULL AS counted,
           t->>'method' AS method, (t->>'amount')::numeric * CASE WHEN sale THEN 1 ELSE -1 END AS amount
    FROM movements CROSS JOIN LATERAL jsonb_array_elements(facts->'tenders') t
)
SELECT currency, count(DISTINCT id) FILTER (WHERE counted),
       COALESCE(sum(amount) FILTER (WHERE method='cash'),0)::text,
       COALESCE(sum(amount) FILTER (WHERE method='card'),0)::text,
       COALESCE(sum(amount) FILTER (WHERE method='qr'),0)::text,
       sum(amount)::text
FROM amounts GROUP BY currency ORDER BY currency
