-- Core accounting schema (PostgreSQL 14+).
-- Amounts are stored as integer halalas (1 SAR = 100 halalas); no floats.
-- Posted journal data is append-only: corrections are made by reversal entries.

CREATE TABLE branches (
    id         BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    code       TEXT    NOT NULL UNIQUE CHECK (btrim(code) <> ''),
    name_ar    TEXT    NOT NULL CHECK (btrim(name_ar) <> ''),
    name_en    TEXT,
    is_active  BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

-- Every installation starts with one branch, so a single-branch business needs no setup.
INSERT INTO branches (code, name_ar, name_en) VALUES ('01', 'الفرع الرئيسي', 'Main branch');

CREATE TABLE accounts (
    id          BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    code        TEXT    NOT NULL UNIQUE CHECK (btrim(code) <> ''),
    name_ar     TEXT    NOT NULL CHECK (btrim(name_ar) <> ''),
    name_en     TEXT,
    kind        TEXT    NOT NULL CHECK (kind IN ('asset', 'liability', 'equity', 'revenue', 'expense')),
    parent_id   BIGINT  REFERENCES accounts (id),
    is_postable BOOLEAN NOT NULL DEFAULT TRUE,
    is_active   BOOLEAN NOT NULL DEFAULT TRUE,
    created_at  TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX accounts_parent_idx ON accounts (parent_id);

CREATE TABLE journal_entries (
    id                BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    entry_date        DATE   NOT NULL,
    branch_id         BIGINT NOT NULL REFERENCES branches (id),
    memo              TEXT   NOT NULL DEFAULT '',
    -- What produced the entry: 'manual', or later an invoice, voucher, POS shift...
    -- source_id then points at that document so it can be linked to its entry.
    source_type       TEXT   NOT NULL DEFAULT 'manual' CHECK (btrim(source_type) <> ''),
    source_id         BIGINT,
    -- Set when this entry reverses another one. One reversal per entry at most.
    reverses_entry_id BIGINT UNIQUE REFERENCES journal_entries (id),
    created_by        BIGINT, -- will reference users(id) once the users table exists
    created_at        TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX journal_entries_date_idx ON journal_entries (entry_date);
CREATE INDEX journal_entries_branch_date_idx ON journal_entries (branch_id, entry_date);
CREATE INDEX journal_entries_source_idx ON journal_entries (source_type, source_id);

CREATE TABLE journal_lines (
    id             BIGINT GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    entry_id       BIGINT NOT NULL REFERENCES journal_entries (id),
    line_no        INT    NOT NULL CHECK (line_no > 0),
    account_id     BIGINT NOT NULL REFERENCES accounts (id),
    debit_halalas  BIGINT NOT NULL DEFAULT 0 CHECK (debit_halalas >= 0),
    credit_halalas BIGINT NOT NULL DEFAULT 0 CHECK (credit_halalas >= 0),
    memo           TEXT,
    -- Exactly one side carries a positive amount.
    CHECK ((debit_halalas > 0) <> (credit_halalas > 0)),
    UNIQUE (entry_id, line_no)
);

CREATE INDEX journal_lines_account_idx ON journal_lines (account_id);

-- Only leaf (postable) accounts may receive journal lines.
CREATE FUNCTION check_line_account_postable() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF NOT (SELECT is_postable FROM accounts WHERE id = NEW.account_id) THEN
        RAISE EXCEPTION 'account % is a group account and cannot be posted to', NEW.account_id;
    END IF;
    RETURN NEW;
END $$;

CREATE TRIGGER journal_lines_postable
    BEFORE INSERT ON journal_lines
    FOR EACH ROW EXECUTE FUNCTION check_line_account_postable();

-- Every entry must have at least two lines and equal debit and credit totals.
-- Checked at COMMIT so lines can be inserted one by one inside a transaction.
CREATE FUNCTION check_entry_balanced() RETURNS trigger
LANGUAGE plpgsql AS $$
DECLARE
    eid       BIGINT;
    total_d   BIGINT;
    total_c   BIGINT;
    line_cnt  BIGINT;
BEGIN
    IF TG_TABLE_NAME = 'journal_entries' THEN
        eid := NEW.id;
    ELSE
        eid := NEW.entry_id;
    END IF;

    SELECT COALESCE(SUM(debit_halalas), 0), COALESCE(SUM(credit_halalas), 0), COUNT(*)
      INTO total_d, total_c, line_cnt
      FROM journal_lines WHERE entry_id = eid;

    IF line_cnt < 2 THEN
        RAISE EXCEPTION 'journal entry % needs at least two lines', eid;
    END IF;
    IF total_d <> total_c THEN
        RAISE EXCEPTION 'journal entry % is not balanced (debit %, credit %)', eid, total_d, total_c;
    END IF;
    RETURN NULL;
END $$;

CREATE CONSTRAINT TRIGGER journal_entries_balanced
    AFTER INSERT ON journal_entries
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_entry_balanced();

CREATE CONSTRAINT TRIGGER journal_lines_balanced
    AFTER INSERT ON journal_lines
    DEFERRABLE INITIALLY DEFERRED
    FOR EACH ROW EXECUTE FUNCTION check_entry_balanced();

-- Append-only: posted entries and lines can never be changed or removed.
CREATE FUNCTION forbid_journal_mutation() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION '% on % is not allowed: post a reversal entry instead', TG_OP, TG_TABLE_NAME;
END $$;

CREATE TRIGGER journal_entries_append_only
    BEFORE UPDATE OR DELETE ON journal_entries
    FOR EACH ROW EXECUTE FUNCTION forbid_journal_mutation();

CREATE TRIGGER journal_lines_append_only
    BEFORE UPDATE OR DELETE ON journal_lines
    FOR EACH ROW EXECUTE FUNCTION forbid_journal_mutation();

CREATE TRIGGER journal_entries_no_truncate
    BEFORE TRUNCATE ON journal_entries
    FOR EACH STATEMENT EXECUTE FUNCTION forbid_journal_mutation();

CREATE TRIGGER journal_lines_no_truncate
    BEFORE TRUNCATE ON journal_lines
    FOR EACH STATEMENT EXECUTE FUNCTION forbid_journal_mutation();

-- Trial balance: net balance per account across all posted lines.
CREATE VIEW trial_balance AS
SELECT a.id,
       a.code,
       a.name_ar,
       GREATEST(SUM(l.debit_halalas) - SUM(l.credit_halalas), 0)  AS debit_balance_halalas,
       GREATEST(SUM(l.credit_halalas) - SUM(l.debit_halalas), 0)  AS credit_balance_halalas
FROM accounts a
JOIN journal_lines l ON l.account_id = a.id
GROUP BY a.id, a.code, a.name_ar;

-- Same, split by branch (net balance per account within each branch).
CREATE VIEW trial_balance_by_branch AS
SELECT e.branch_id,
       a.id AS account_id,
       a.code,
       a.name_ar,
       GREATEST(SUM(l.debit_halalas) - SUM(l.credit_halalas), 0)  AS debit_balance_halalas,
       GREATEST(SUM(l.credit_halalas) - SUM(l.debit_halalas), 0)  AS credit_balance_halalas
FROM journal_lines l
JOIN journal_entries e ON e.id = l.entry_id
JOIN accounts a ON a.id = l.account_id
GROUP BY e.branch_id, a.id, a.code, a.name_ar;
