-- Phase 2 documents: sales and purchase invoices, their returns, and the
-- perpetual stock they move (weighted average cost per item and warehouse).

-- Service items bought on a purchase invoice post to this expense account.
ALTER TABLE posting_accounts DROP CONSTRAINT posting_accounts_key_check;
ALTER TABLE posting_accounts ADD CONSTRAINT posting_accounts_key_check CHECK (key IN (
    'customers_group', 'suppliers_group', 'cash', 'sales', 'sales_returns',
    'vat_output', 'vat_input', 'inventory', 'cogs', 'purchases'));

-- Gap-free numbers per kind of invoice, taken inside the posting transaction.
CREATE TABLE invoice_sequences (
    kind    TEXT   PRIMARY KEY CHECK (kind IN ('sale', 'sale_return', 'purchase', 'purchase_return')),
    last_no BIGINT NOT NULL DEFAULT 0 CHECK (last_no >= 0)
);
INSERT INTO invoice_sequences (kind) VALUES ('sale'), ('sale_return'), ('purchase'), ('purchase_return');

-- Amounts in halalas. A posted invoice is never edited: a return is a new
-- invoice that points at the original.
CREATE TABLE invoices (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    kind          TEXT   NOT NULL CHECK (kind IN ('sale', 'sale_return', 'purchase', 'purchase_return')),
    number        BIGINT NOT NULL CHECK (number > 0),
    invoice_date  DATE   NOT NULL,
    payment       TEXT   NOT NULL CHECK (payment IN ('cash', 'credit')),
    party_id      BIGINT REFERENCES parties (id),
    warehouse_id  BIGINT NOT NULL REFERENCES warehouses (id),
    branch_id     BIGINT NOT NULL REFERENCES branches (id),
    original_id   BIGINT REFERENCES invoices (id),
    -- The supplier's own invoice number, on purchases.
    party_ref     TEXT,
    memo          TEXT   NOT NULL DEFAULT '',
    net_halalas   BIGINT NOT NULL CHECK (net_halalas >= 0),
    vat_halalas   BIGINT NOT NULL CHECK (vat_halalas >= 0),
    total_halalas BIGINT NOT NULL CHECK (total_halalas = net_halalas + vat_halalas),
    entry_id      BIGINT NOT NULL UNIQUE REFERENCES journal_entries (id),
    created_by    BIGINT NOT NULL REFERENCES users (id),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    UNIQUE (kind, number),
    CHECK (payment = 'cash' OR party_id IS NOT NULL),
    CHECK ((kind IN ('sale_return', 'purchase_return')) = (original_id IS NOT NULL))
);
CREATE INDEX invoices_date_idx ON invoices (invoice_date);
CREATE INDEX invoices_party_idx ON invoices (party_id);
CREATE INDEX invoices_original_idx ON invoices (original_id);

CREATE TABLE invoice_lines (
    invoice_id       BIGINT NOT NULL REFERENCES invoices (id),
    line_no          INT    NOT NULL CHECK (line_no > 0),
    item_id          BIGINT NOT NULL REFERENCES items (id),
    qty_milli        BIGINT NOT NULL CHECK (qty_milli > 0),
    price_halalas    BIGINT NOT NULL CHECK (price_halalas >= 0),
    discount_halalas BIGINT NOT NULL DEFAULT 0 CHECK (discount_halalas >= 0),
    net_halalas      BIGINT NOT NULL CHECK (net_halalas >= 0),
    vat_rate_bp      INT    NOT NULL CHECK (vat_rate_bp BETWEEN 0 AND 10000),
    vat_halalas      BIGINT NOT NULL CHECK (vat_halalas >= 0),
    -- Stock value this line moved in or out (0 for services).
    cost_halalas     BIGINT NOT NULL DEFAULT 0 CHECK (cost_halalas >= 0),
    -- On a return: the line of the original invoice it returns.
    original_line_no INT,
    PRIMARY KEY (invoice_id, line_no)
);

-- Current quantity and value of each stock item in each warehouse; the
-- average cost is value / quantity.
CREATE TABLE stock_balances (
    item_id       BIGINT NOT NULL REFERENCES items (id),
    warehouse_id  BIGINT NOT NULL REFERENCES warehouses (id),
    qty_milli     BIGINT NOT NULL DEFAULT 0 CHECK (qty_milli >= 0),
    value_halalas BIGINT NOT NULL DEFAULT 0 CHECK (value_halalas >= 0),
    PRIMARY KEY (item_id, warehouse_id),
    CHECK (qty_milli > 0 OR value_halalas = 0)
);

-- Every movement, signed: positive in, negative out.
CREATE TABLE stock_moves (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    item_id       BIGINT NOT NULL REFERENCES items (id),
    warehouse_id  BIGINT NOT NULL REFERENCES warehouses (id),
    move_date     DATE   NOT NULL,
    qty_milli     BIGINT NOT NULL CHECK (qty_milli <> 0),
    value_halalas BIGINT NOT NULL,
    invoice_id    BIGINT REFERENCES invoices (id),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX stock_moves_item_idx ON stock_moves (item_id, warehouse_id, move_date);

INSERT INTO role_permissions (role_id, permission)
SELECT r.id, p FROM roles r, unnest(ARRAY['sales.post', 'purchases.post']) AS p
WHERE r.name IN ('admin', 'accountant');
