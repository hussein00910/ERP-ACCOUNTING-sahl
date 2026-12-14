import { useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { Printer, X } from "lucide-react";
import type { Company, Quotation } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { formatQty, formatRate, halalas, parseQty } from "./calc";

/** Labels of the printed quotation, Arabic with English beside, like the tax invoice. */
const L = {
  title: ["عرض سعر", "Quotation"],
  number: ["رقم العرض", "Quotation No."],
  date: ["التاريخ", "Date"],
  validUntil: ["صالح حتى", "Valid until"],
  customer: ["العميل", "Customer"],
  vatNo: ["الرقم الضريبي", "VAT No."],
  crNo: ["السجل التجاري", "CR No."],
  item: ["الصنف", "Item"],
  qty: ["الكمية", "Qty"],
  price: ["سعر الوحدة", "Unit price"],
  discount: ["الخصم", "Discount"],
  net: ["المبلغ قبل الضريبة", "Amount excl. VAT"],
  rate: ["نسبة الضريبة", "VAT rate"],
  vat: ["ضريبة القيمة المضافة", "VAT"],
  lineTotal: ["المجموع شامل الضريبة", "Total incl. VAT"],
  totalNet: ["الإجمالي غير شامل الضريبة", "Total excl. VAT"],
  totalVat: ["مجموع ضريبة القيمة المضافة", "Total VAT"],
  total: ["الإجمالي شامل الضريبة", "Total incl. VAT"],
  currency: ["ريال سعودي", "SAR"],
  note: ["هذا عرض سعر وليس فاتورة ضريبية.", "This is a quotation, not a tax invoice."],
} as const;

function Both({ pair }: { pair: readonly [string, string] }) {
  return (
    <>
      {pair[0]} <span className="en">{pair[1]}</span>
    </>
  );
}

const address = (c: Company) => [c.building_no, c.street, c.district, c.city, c.postal_code].filter(Boolean).join("، ");

/** The printable quotation, shown over the app; "Print" prints this sheet only. */
export function QuotationPrint({ quotation: q, onClose }: { quotation: Quotation; onClose: () => void }) {
  const { t, lang } = useI18n();
  const { client } = useActiveSession();
  const [company, setCompany] = useState<Company | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    client.company().then(setCompany, (err: unknown) => setError(errorText(err, lang, t)));
  }, [client, lang, t]);

  useEffect(() => {
    document.body.classList.add("printing-invoice");
    const onKey = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", onKey);
    return () => {
      document.body.classList.remove("printing-invoice");
      window.removeEventListener("keydown", onKey);
    };
  }, [onClose]);

  return createPortal(
    <div className="print-root" role="dialog" aria-label={t("quote.preview")}>
      <div className="print-actions no-print">
        <button className="btn primary" onClick={() => window.print()} disabled={!company}>
          <Printer size={16} aria-hidden /> {t("tax.print")}
        </button>
        <button className="btn" onClick={onClose}>
          <X size={16} aria-hidden /> {t("common.close")}
        </button>
        {error && (
          <span className="error" role="alert">
            {error}
          </span>
        )}
      </div>

      <article className="tax-sheet" dir="rtl" lang="ar">
        <header className="tax-top">
          <div className="seller">
            <h2>{company?.name_ar}</h2>
            {company?.name_en && <div className="en" dir="ltr">{company.name_en}</div>}
            {company && address(company) && <div>{address(company)}</div>}
            {company?.vat_number && (
              <div>
                <Both pair={L.vatNo} />: <bdi dir="ltr">{company.vat_number}</bdi>
              </div>
            )}
            {company?.cr_number && (
              <div>
                <Both pair={L.crNo} />: <bdi dir="ltr">{company.cr_number}</bdi>
              </div>
            )}
            {company?.phone && <bdi dir="ltr">{company.phone}</bdi>}
          </div>
        </header>

        <h1 className="tax-title">
          <Both pair={L.title} />
        </h1>

        <table className="tax-meta">
          <tbody>
            <tr>
              <th>
                <Both pair={L.number} />
              </th>
              <td>
                <bdi dir="ltr">{q.number}</bdi>
              </td>
              <th>
                <Both pair={L.date} />
              </th>
              <td>
                <bdi dir="ltr">{q.date}</bdi>
              </td>
            </tr>
            <tr>
              <th>
                <Both pair={L.customer} />
              </th>
              <td>{q.party_name ?? ""}</td>
              <th>
                <Both pair={L.validUntil} />
              </th>
              <td>
                <bdi dir="ltr">{q.valid_until ?? "—"}</bdi>
              </td>
            </tr>
            {q.party_vat_number && (
              <tr>
                <th>
                  <Both pair={L.vatNo} />
                </th>
                <td colSpan={3}>
                  <bdi dir="ltr">{q.party_vat_number}</bdi>
                </td>
              </tr>
            )}
          </tbody>
        </table>

        <table className="tax-lines">
          <thead>
            <tr>
              <th>#</th>
              <th>
                <Both pair={L.item} />
              </th>
              <th>
                <Both pair={L.qty} />
              </th>
              <th>
                <Both pair={L.price} />
              </th>
              <th>
                <Both pair={L.discount} />
              </th>
              <th>
                <Both pair={L.net} />
              </th>
              <th>
                <Both pair={L.rate} />
              </th>
              <th>
                <Both pair={L.vat} />
              </th>
              <th>
                <Both pair={L.lineTotal} />
              </th>
            </tr>
          </thead>
          <tbody>
            {q.lines.map((l) => (
              <tr key={l.line_no}>
                <td className="num">{l.line_no}</td>
                <td>
                  {l.item_name_ar}
                  {l.item_name_en && <div className="en">{l.item_name_en}</div>}
                </td>
                <td className="num">
                  {formatQty(parseQty(l.qty) ?? 0n)} <span className="unit">{l.unit_ar}</span>
                </td>
                <td className="num">{formatMoney(halalas(l.price))}</td>
                <td className="num">{formatMoney(halalas(l.discount))}</td>
                <td className="num">{formatMoney(halalas(l.net))}</td>
                <td className="num">{formatRate(l.vat_rate)}</td>
                <td className="num">{formatMoney(halalas(l.vat))}</td>
                <td className="num">{formatMoney(halalas(l.total))}</td>
              </tr>
            ))}
          </tbody>
        </table>

        <table className="tax-totals">
          <tbody>
            <tr>
              <th>
                <Both pair={L.totalNet} />
              </th>
              <td className="num">{formatMoney(halalas(q.net))}</td>
            </tr>
            <tr>
              <th>
                <Both pair={L.totalVat} />
              </th>
              <td className="num">{formatMoney(halalas(q.vat))}</td>
            </tr>
            <tr className="grand">
              <th>
                <Both pair={L.total} />
              </th>
              <td className="num" data-testid="quote-total">
                {formatMoney(halalas(q.total))} <Both pair={L.currency} />
              </td>
            </tr>
          </tbody>
        </table>
        {q.memo && <p className="tax-memo">{q.memo}</p>}
        <p className="tax-memo">
          <Both pair={L.note} />
        </p>
      </article>
    </div>,
    document.body,
  );
}
