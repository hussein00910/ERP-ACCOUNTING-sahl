-- Receipt and payment vouchers.
--
-- Voucher numbers are gap-free per kind: the posting transaction bumps
-- last_no with UPDATE ... RETURNING, so the row lock serializes concurrent
-- vouchers of one kind and a rolled-back voucher gives its number back.
CREATE TABLE voucher_sequences (
    kind    TEXT   PRIMARY KEY CHECK (kind IN ('receipt', 'payment')),
    last_no BIGINT NOT NULL CHECK (last_no >= 0)
);

INSERT INTO voucher_sequences (kind, last_no) VALUES ('receipt', 0), ('payment', 0);

-- Backstop: a voucher number identifies exactly one entry. (Reversals of a
-- voucher entry use source_type 'journal_reversal', so they are not affected.)
CREATE UNIQUE INDEX journal_entries_voucher_source_key
    ON journal_entries (source_type, source_id)
    WHERE source_type IN ('receipt_voucher', 'payment_voucher');
