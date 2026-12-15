-- Phase 2 master data: posting settings, customers and suppliers, warehouses
-- and items. Documents (invoices, returns) and stock movements come later.

-- Which account each kind of posting uses. Keys are fixed by the server;
-- a key with no row is not configured yet, and documents that need it are
-- refused until an administrator sets it.
CREATE TABLE posting_accounts (
    key        TEXT   PRIMARY KEY CHECK (key IN (
                   'customers_group', 'suppliers_group', 'cash', 'sales',
                   'sales_returns', 'vat_output', 'vat_input', 'inventory', 'cogs')),
    account_id BIGINT NOT NULL REFERENCES accounts (id)
);

-- A customer or supplier. Each has its own postable sub-account, created
-- under the configured group, so its statement is an ordinary account
-- statement and its balance shows in every report.
CREATE TABLE parties (
    id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    kind       TEXT    NOT NULL CHECK (kind IN ('customer', 'supplier')),
    name_ar    TEXT    NOT NULL CHECK (btrim(name_ar) <> ''),
    name_en    TEXT,
    -- KSA VAT registration number: 15 digits, first and last digit 3.
    vat_number TEXT    CHECK (vat_number ~ '^3[0-9]{13}3$'),
    phone      TEXT,
    address    TEXT,
    account_id BIGINT  NOT NULL UNIQUE REFERENCES accounts (id),
    is_active  BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX parties_kind_idx ON parties (kind);

CREATE TABLE warehouses (
    id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    code       TEXT    NOT NULL UNIQUE CHECK (btrim(code) <> ''),
    name_ar    TEXT    NOT NULL CHECK (btrim(name_ar) <> ''),
    name_en    TEXT,
    branch_id  BIGINT  NOT NULL REFERENCES branches (id),
    is_active  BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO warehouses (code, name_ar, name_en, branch_id)
SELECT '01', 'المستودع الرئيسي', 'Main warehouse', id FROM branches WHERE code = '01';

-- Quantities are in thousandths of the unit (milli-units), so 1.5 kg is
-- 1500: never floating point, like money in halalas.
CREATE TABLE items (
    id                 BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    code               TEXT    NOT NULL UNIQUE CHECK (btrim(code) <> ''),
    barcode            TEXT    UNIQUE CHECK (btrim(barcode) <> ''),
    name_ar            TEXT    NOT NULL CHECK (btrim(name_ar) <> ''),
    name_en            TEXT,
    unit_ar            TEXT    NOT NULL CHECK (btrim(unit_ar) <> ''),
    unit_en            TEXT,
    -- 'stock' items are counted in warehouses; 'service' items are not.
    kind               TEXT    NOT NULL CHECK (kind IN ('stock', 'service')),
    sale_price_halalas BIGINT  NOT NULL DEFAULT 0 CHECK (sale_price_halalas >= 0),
    -- VAT rate in basis points: 1500 is 15 %.
    vat_rate_bp        INT     NOT NULL DEFAULT 1500 CHECK (vat_rate_bp BETWEEN 0 AND 10000),
    -- Shortage alert when the stock falls to or below this quantity.
    min_qty_milli      BIGINT  NOT NULL DEFAULT 0 CHECK (min_qty_milli >= 0),
    is_active          BOOLEAN NOT NULL DEFAULT TRUE,
    created_at         TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Master data is maintained by admins and accountants; the posting
-- settings only by admins.
INSERT INTO role_permissions (role_id, permission)
SELECT id, 'masters.write' FROM roles WHERE name IN ('admin', 'accountant');

INSERT INTO role_permissions (role_id, permission)
SELECT id, 'settings.manage' FROM roles WHERE name = 'admin';
