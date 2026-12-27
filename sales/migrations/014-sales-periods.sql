CREATE INDEX commerce_sales_periods ON commerce_sales_history
    (tenant_id, company_id, recorded_at, document_id)
    WHERE to_status IN ('confirmed','received') AND from_status IS DISTINCT FROM to_status;
