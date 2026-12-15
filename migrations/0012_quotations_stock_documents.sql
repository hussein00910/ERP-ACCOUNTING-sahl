-- Phase 2, rest of sales and inventory: quotations (converted to sales
-- invoices), stock adjustments and stocktakes posting to the ledger, and
-- transfers between warehouses. Every stock movement keeps pointing at the
-- document that made it, for the item movement report.

-- Inventory gains and losses from adjustments and stocktakes post here.
ALTER TABLE posting_accounts DROP CONSTRAINT posting_accounts_key_check;
ALTER TABLE posting_accounts ADD CONSTRAINT posting_accounts_key_check CHECK (key IN (
    'customers_group', 'suppliers_group', 'cash', 'sales', 'sales_returns',
    'vat_output', 'vat_input', 'inventory', 'cogs', 'purchases', 'stock_adjustment'));

-- Gap-free numbers for the documents that are not invoices.
CREATE TABLE document_sequences (
    kind    TEXT   PRIMARY KEY CHECK (kind IN ('quotation', 'stock_adjustment', 'stock_transfer')),
    last_no BIGINT NOT NULL DEFAULT 0 CHECK (last_no >= 0)
);
INSERT INTO document_sequences (kind) VALUES ('quotation'), ('stock_adjustment'), ('stock_transfer');

-- A price offer to a customer. It posts nothing; converting it posts a
-- sales invoice with the same lines and prices, once.
CREATE TABLE quotations (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    number        BIGINT NOT NULL UNIQUE CHECK (number > 0),
    quote_date    DATE   NOT NULL,
    valid_until   DATE,
    party_id      BIGINT REFERENCES parties (id),
    memo          TEXT   NOT NULL DEFAULT '',
    net_halalas   BIGINT NOT NULL CHECK (net_halalas >= 0),
    vat_halalas   BIGINT NOT NULL CHECK (vat_halalas >= 0),
    total_halalas BIGINT NOT NULL CHECK (total_halalas = net_halalas + vat_halalas),
    status        TEXT   NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'converted', 'cancelled')),
    invoice_id    BIGINT UNIQUE REFERENCES invoices (id),
    created_by    BIGINT NOT NULL REFERENCES users (id),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK ((status = 'converted') = (invoice_id IS NOT NULL)),
    CHECK (valid_until IS NULL OR valid_until >= quote_date)
);
CREATE INDEX quotations_date_idx ON quotations (quote_date);

CREATE TABLE quotation_lines (
    quotation_id     BIGINT NOT NULL REFERENCES quotations (id),
    line_no          INT    NOT NULL CHECK (line_no > 0),
    item_id          BIGINT NOT NULL REFERENCES items (id),
    qty_milli        BIGINT NOT NULL CHECK (qty_milli > 0),
    price_halalas    BIGINT NOT NULL CHECK (price_halalas >= 0),
    discount_halalas BIGINT NOT NULL DEFAULT 0 CHECK (discount_halalas >= 0),
    net_halalas      BIGINT NOT NULL CHECK (net_halalas >= 0),
    vat_rate_bp      INT    NOT NULL CHECK (vat_rate_bp BETWEEN 0 AND 10000),
    vat_halalas      BIGINT NOT NULL CHECK (vat_halalas >= 0),
    PRIMARY KEY (quotation_id, line_no)
);

-- A stock adjustment ('adjust': signed quantity changes with a reason) or a
-- stocktake ('count': counted quantities, the difference from the books is
-- what moves). The entry is missing when no value moved.
CREATE TABLE stock_adjustments (
    id            BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    number        BIGINT NOT NULL UNIQUE CHECK (number > 0),
    kind          TEXT   NOT NULL CHECK (kind IN ('adjust', 'count')),
    adjust_date   DATE   NOT NULL,
    warehouse_id  BIGINT NOT NULL REFERENCES warehouses (id),
    memo          TEXT   NOT NULL DEFAULT '',
    -- Value added minus value taken out, in halalas.
    value_halalas BIGINT NOT NULL,
    entry_id      BIGINT UNIQUE REFERENCES journal_entries (id),
    created_by    BIGINT NOT NULL REFERENCES users (id),
    created_at    TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE TABLE stock_adjustment_lines (
    adjustment_id BIGINT NOT NULL REFERENCES stock_adjustments (id),
    line_no       INT    NOT NULL CHECK (line_no > 0),
    item_id       BIGINT NOT NULL REFERENCES items (id),
    -- Quantity in the books when posted, and the counted one on a stocktake.
    book_milli    BIGINT NOT NULL CHECK (book_milli >= 0),
    counted_milli BIGINT CHECK (counted_milli >= 0),
    -- Signed: positive in, negative out; zero on a stocktake line that matched.
    qty_milli     BIGINT NOT NULL,
    value_halalas BIGINT NOT NULL,
    PRIMARY KEY (adjustment_id, line_no)
);

-- Moving stock from one warehouse to another at its average cost. It moves
-- no money between accounts, so it posts no entry.
CREATE TABLE stock_transfers (
    id                BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    number            BIGINT NOT NULL UNIQUE CHECK (number > 0),
    transfer_date     DATE   NOT NULL,
    from_warehouse_id BIGINT NOT NULL REFERENCES warehouses (id),
    to_warehouse_id   BIGINT NOT NULL REFERENCES warehouses (id),
    memo              TEXT   NOT NULL DEFAULT '',
    value_halalas     BIGINT NOT NULL CHECK (value_halalas >= 0),
    created_by        BIGINT NOT NULL REFERENCES users (id),
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now(),
    CHECK (from_warehouse_id <> to_warehouse_id)
);

CREATE TABLE stock_transfer_lines (
    transfer_id   BIGINT NOT NULL REFERENCES stock_transfers (id),
    line_no       INT    NOT NULL CHECK (line_no > 0),
    item_id       BIGINT NOT NULL REFERENCES items (id),
    qty_milli     BIGINT NOT NULL CHECK (qty_milli > 0),
    value_halalas BIGINT NOT NULL CHECK (value_halalas >= 0),
    PRIMARY KEY (transfer_id, line_no)
);

ALTER TABLE stock_moves
    ADD COLUMN adjustment_id BIGINT REFERENCES stock_adjustments (id),
    ADD COLUMN transfer_id   BIGINT REFERENCES stock_transfers (id),
    ADD CONSTRAINT stock_moves_one_document CHECK (
        num_nonnulls(invoice_id, adjustment_id, transfer_id) <= 1);

INSERT INTO role_permissions (role_id, permission)
SELECT id, 'inventory.post' FROM roles WHERE name IN ('admin', 'accountant');
