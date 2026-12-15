-- The business that issues the invoices (the seller on tax invoices and in
-- their ZATCA QR code). One row only; it is created empty and filled in by
-- an administrator from the settings screen.
CREATE TABLE company (
    id          SMALLINT PRIMARY KEY DEFAULT 1 CHECK (id = 1),
    name_ar     TEXT NOT NULL DEFAULT '',
    name_en     TEXT,
    -- KSA VAT registration number: 15 digits, first and last digit 3.
    vat_number  TEXT CHECK (vat_number ~ '^3[0-9]{13}3$'),
    cr_number   TEXT,
    street      TEXT,
    building_no TEXT,
    district    TEXT,
    city        TEXT,
    postal_code TEXT,
    phone       TEXT,
    updated_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

INSERT INTO company (id) VALUES (1);
