import { useEffect, useMemo, useState } from "react";
import { createPortal } from "react-dom";
import { CircleCheck, Printer, Send, TriangleAlert, X } from "lucide-react";
import qrcode from "qrcode-generator";
import type { Company, Invoice, ZatcaDocument } from "../../api/client";
import { errorText } from "../../api/errors";
import { useI18n } from "../../i18n/I18n";
import { formatMoney } from "../../lib/money";
import { useActiveSession } from "../../session/Session";
import { formatQty, formatRate, halalas, parseQty } from "./calc";

/**
 * The printed document's labels. VAT rules require the visible fields of a
 * tax invoice in Arabic; English is added beside them, so the printout reads
 * the same whatever the screen language.
 */
const L = {
  standard: ["فاتورة ضريبية", "Tax Invoice"],
  simplified: ["فاتورة ضريبية مبسطة", "Simplified Tax Invoice"],
  credit: ["إشعار دائن", "Credit Note"],
  creditSimplified: ["إشعار دائن مبسط", "Simplified Credit Note"],
  seller: ["البائع", "Seller"],
  buyer: ["المشتري", "Buyer"],
  vatNo: ["الرقم الضريبي", "VAT No."],
  crNo: ["السجل التجاري", "CR No."],
  number: ["رقم الفاتورة", "Invoice No."],
  noteNumber: ["رقم الإشعار", "Note No."],
  issued: ["تاريخ ووقت الإصدار", "Issue date & time"],
  date: ["تاريخ الفاتورة", "Invoice date"],
  original: ["الفاتورة الأصلية", "Original invoice"],
  payment: ["طريقة الدفع", "Payment"],
  cash: ["نقدي", "Cash"],
  credit_: ["آجل", "Credit"],
  item: ["الصنف", "Item"],
  qty: ["الكمية", "Qty"],
  price: ["سعر الوحدة", "Unit price"],
  discount: ["الخصم", "Discount"],
  net: ["المبلغ الخاضع للضريبة", "Taxable amount"],
  rate: ["نسبة الضريبة", "VAT rate"],
  vat: ["ضريبة القيمة المضافة", "VAT"],
  lineTotal: ["المجموع شامل الضريبة", "Total incl. VAT"],
  totalNet: ["الإجمالي غير شامل ضريبة القيمة المضافة", "Total excl. VAT"],
  totalVat: ["مجموع ضريبة القيمة المضافة", "Total VAT"],
  total: ["الإجمالي المستحق شامل الضريبة", "Total amount due incl. VAT"],
  currency: ["ريال سعودي", "SAR"],
} as const;

function Both({ pair }: { pair: readonly [string, string] }) {
  return (
    <>
      {pair[0]} <span className="en">{pair[1]}</span>
    </>
  );
}

/** A standard invoice has a buyer with a VAT number (B2B); otherwise it is simplified (B2C). */
export function documentTitle(inv: Pick<Invoice, "kind" | "party_vat_number">): readonly [string, string] {
  const standard = Boolean(inv.party_vat_number);
  if (inv.kind === "sale_return") return standard ? L.credit : L.creditSimplified;
  return standard ? L.standard : L.simplified;
}

/** The UTC issue time shown in Riyadh time: "2026-12-11 14:05:09". */
export function riyadhTime(utc: string): string {
  const d = new Date(utc);
  if (Number.isNaN(d.getTime())) return utc;
  const parts = new Intl.DateTimeFormat("en-CA", {
    timeZone: "Asia/Riyadh",
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
    hour: "2-digit",
    minute: "2-digit",
    second: "2-digit",
    hourCycle: "h23",
  }).formatToParts(d);
  const get = (t: string) => parts.find((p) => p.type === t)?.value ?? "";
  return `${get("year")}-${get("month")}-${get("day")} ${get("hour")}:${get("minute")}:${get("second")}`;
}

/** The QR code as an SVG string (error correction M, size picked to fit the data). */
export function qrSvg(payload: string): string {
  const qr = qrcode(0, "M");
  qr.addData(payload, "Byte");
  qr.make();
  return qr.createSvgTag({ cellSize: 4, margin: 2, scalable: true });
}

const address = (c: Company) => [c.building_no, c.street, c.district, c.city, c.postal_code].filter(Boolean).join("، ");

/**
 * The printable tax invoice (or credit note) of a sale, with the ZATCA
 * phase-1 QR code. Shown over the app; "Print" prints this sheet only.
 */
export function TaxInvoice({ invoice, onClose }: { invoice: Invoice; onClose: () => void }) {
  const { t, lang } = useI18n();
  const { client, can } = useActiveSession();
  const [company, setCompany] = useState<Company | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [zatca, setZatca] = useState<ZatcaDocument | null>(invoice.zatca ?? null);
  const [sending, setSending] = useState(false);

  async function send() {
    setSending(true);
    setError(null);
    try {
      setZatca(await client.sendToZatca(invoice.id));
    } catch (err) {
      setError(errorText(err, lang, t));
    } finally {
      setSending(false);
    }
  }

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

  // Once signed for ZATCA, the QR (tags 1-9) comes from the signed or cleared document.
  const qrPayload = zatca?.qr ?? invoice.qr;
  const svg = useMemo(() => (qrPayload ? qrSvg(qrPayload) : null), [qrPayload]);
  const accepted = zatca?.status === "cleared" || zatca?.status === "reported";
  const isReturn = invoice.kind === "sale_return";
  const missing = company !== null && (!company.name_ar || !company.vat_number);

  return createPortal(
    <div className="print-root" role="dialog" aria-label={t("tax.preview")}>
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
        <span className={accepted ? "ok" : zatca?.status === "rejected" ? "error" : "hint"} role="status" data-testid="zatca-status">
          {accepted && <CircleCheck size={16} aria-hidden />} {t(`zatca.doc.${zatca?.status ?? "unsigned"}`)}
          {zatca?.last_error && <bdi dir="ltr"> ({zatca.last_error})</bdi>}
        </span>
        {!accepted && zatca?.status !== "rejected" && can("sales.post") && (
          <button className="btn" onClick={() => void send()} disabled={sending}>
            <Send size={16} aria-hidden /> {t("zatca.send")}
          </button>
        )}
        {zatca && zatca.messages.length > 0 && (
          <ul className="hint" dir="ltr">
            {zatca.messages.map((m) => (
              <li key={m}>{m}</li>
            ))}
          </ul>
        )}
        {(missing || (company && !qrPayload)) && (
          <span className="warn" role="alert">
            <TriangleAlert size={16} aria-hidden /> {t("tax.noQr")}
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
          <div className="qr" aria-label="QR" data-testid="tax-qr">
            {/* qrcode-generator builds the SVG from the payload alone; no user HTML goes in. */}
            {svg && <span dangerouslySetInnerHTML={{ __html: svg }} />}
          </div>
        </header>

        <h1 className="tax-title">
          <Both pair={documentTitle(invoice)} />
        </h1>

        <table className="tax-meta">
          <tbody>
            <tr>
              <th>
                <Both pair={isReturn ? L.noteNumber : L.number} />
              </th>
              <td>
                <bdi dir="ltr">{invoice.number}</bdi>
              </td>
              <th>
                <Both pair={L.issued} />
              </th>
              <td>
                <bdi dir="ltr">{riyadhTime(invoice.issued_at)}</bdi>
              </td>
            </tr>
            <tr>
              <th>
                <Both pair={L.date} />
              </th>
              <td>
                <bdi dir="ltr">{invoice.date}</bdi>
              </td>
              <th>
                <Both pair={L.payment} />
              </th>
              <td>
                <Both pair={invoice.payment === "cash" ? L.cash : L.credit_} />
              </td>
            </tr>
            {isReturn && (
              <tr>
                <th>
                  <Both pair={L.original} />
                </th>
                <td colSpan={3}>
                  <bdi dir="ltr">{invoice.original_number}</bdi>
                </td>
              </tr>
            )}
            {invoice.party_name && (
              <tr>
                <th>
                  <Both pair={L.buyer} />
                </th>
                <td>{invoice.party_name}</td>
                <th>{invoice.party_vat_number && <Both pair={L.vatNo} />}</th>
                <td>
                  <bdi dir="ltr">{invoice.party_vat_number}</bdi>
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
            {invoice.lines.map((l) => (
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
              <td className="num">{formatMoney(halalas(invoice.net))}</td>
            </tr>
            <tr>
              <th>
                <Both pair={L.totalVat} />
              </th>
              <td className="num">{formatMoney(halalas(invoice.vat))}</td>
            </tr>
            <tr className="grand">
              <th>
                <Both pair={L.total} />
              </th>
              <td className="num" data-testid="tax-total">
                {formatMoney(halalas(invoice.total))} <Both pair={L.currency} />
              </td>
            </tr>
          </tbody>
        </table>
        {invoice.memo && <p className="tax-memo">{invoice.memo}</p>}
      </article>
    </div>,
    document.body,
  );
}
