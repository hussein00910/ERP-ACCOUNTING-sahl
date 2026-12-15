-- ZATCA e-invoicing phase 2: the EGS unit (this server) with its key and
-- CSIDs, and every document it signed, in counter order.

-- Structured buyer address, required on standard (B2B) tax invoices.
ALTER TABLE parties
    ADD COLUMN street      TEXT,
    ADD COLUMN building_no TEXT CHECK (building_no ~ '^[0-9]{4}$'),
    ADD COLUMN district    TEXT,
    ADD COLUMN city        TEXT,
    ADD COLUMN postal_code TEXT CHECK (postal_code ~ '^[0-9]{5}$');

CREATE TABLE zatca_egs (
    id                    INT  PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    environment           TEXT NOT NULL CHECK (environment IN ('developer-portal', 'simulation', 'core')),
    -- 'compliance': compliance CSID issued, checks not all passed yet;
    -- 'ready': production CSID issued, invoices are signed and sent.
    status                TEXT NOT NULL CHECK (status IN ('compliance', 'ready')),
    private_key_pem       TEXT NOT NULL,
    csr_pem               TEXT NOT NULL,
    egs_serial            TEXT NOT NULL,
    common_name           TEXT NOT NULL,
    invoice_types         TEXT NOT NULL,
    compliance_request_id TEXT NOT NULL,
    compliance_token      TEXT NOT NULL,
    compliance_secret     TEXT NOT NULL,
    production_token      TEXT,
    production_secret     TEXT,
    -- The hash chain: last counter (ICV) used and the last document's hash (PIH).
    counter               BIGINT NOT NULL DEFAULT 0 CHECK (counter >= 0),
    last_hash             TEXT NOT NULL,
    onboarded_at          TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at            TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE zatca_documents (
    invoice_id    BIGINT PRIMARY KEY REFERENCES invoices (id),
    counter       BIGINT NOT NULL UNIQUE CHECK (counter > 0),
    uuid          TEXT   NOT NULL UNIQUE,
    profile       TEXT   NOT NULL CHECK (profile IN ('standard', 'simplified')),
    invoice_hash  TEXT   NOT NULL,
    previous_hash TEXT   NOT NULL,
    signed_xml    TEXT   NOT NULL,
    qr            TEXT   NOT NULL,
    -- pending: signed, not accepted yet (never sent, or ZATCA unreachable);
    -- cleared / reported: accepted; rejected: ZATCA refused it.
    status        TEXT   NOT NULL DEFAULT 'pending'
                  CHECK (status IN ('pending', 'cleared', 'reported', 'rejected')),
    -- The XML ZATCA stamped and returned on clearance.
    cleared_xml   TEXT,
    response      JSONB,
    attempts      INT    NOT NULL DEFAULT 0,
    last_error    TEXT,
    signed_at     TIMESTAMPTZ NOT NULL DEFAULT now(),
    submitted_at  TIMESTAMPTZ
);
CREATE INDEX zatca_documents_status_idx ON zatca_documents (status);
