-- A sales order or delivery loaded from another system keeps that source
-- until cut-over. The mark is set only on insert and can only be cleared.
ALTER TABLE commerce_sales_documents
  DROP CONSTRAINT commerce_sales_documents_status_check;
ALTER TABLE commerce_sales_documents
  ADD CONSTRAINT commerce_sales_documents_status_check
  CHECK (status IN (
    'draft', 'sent', 'accepted', 'rejected', 'expired', 'confirmed',
    'shipped', 'delivered', 'received', 'cancelled', 'finished'
  ));

ALTER TABLE commerce_sales_documents
  ADD COLUMN external_source varchar(80),
  ADD COLUMN external_reference varchar(200),
  ADD COLUMN external_on date,
  ADD CONSTRAINT commerce_sales_documents_external_complete CHECK (
    (external_source IS NULL AND external_reference IS NULL AND external_on IS NULL)
    OR (
      external_source IS NOT NULL AND length(btrim(external_source)) > 0
      AND external_reference IS NOT NULL AND length(btrim(external_reference)) > 0
      AND external_on IS NOT NULL
    )
  );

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

  IF OLD.external_source IS DISTINCT FROM NEW.external_source
     OR OLD.external_reference IS DISTINCT FROM NEW.external_reference
     OR OLD.external_on IS DISTINCT FROM NEW.external_on THEN
    IF NEW.external_source IS NOT NULL
       OR NEW.external_reference IS NOT NULL
       OR NEW.external_on IS NOT NULL THEN
      RAISE EXCEPTION 'Commerce external source can only be cleared' USING ERRCODE = 'restrict_violation';
    END IF;
  END IF;

  RETURN NEW;
END $$;
