import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { acct, fakeServer, type FakeServerOptions } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";

const CHART = [
  acct("1", "الأصول", "asset", null, false),
  acct("1101", "الصندوق", "asset", "1", true),
  acct("1201", "العميل أحمد", "asset", "1", true),
  acct("51", "الإيجار", "expense", null, true),
];

async function open(title: string, opts: FakeServerOptions = { accounts: CHART }) {
  const srv = fakeServer(opts);
  const user = userEvent.setup();
  renderApp(srv.fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  await user.click(await screen.findByRole("button", { name: title }));
  await waitFor(() => expect(srv.calls.some((c) => c.path === "/accounts")).toBe(true));
  return { srv, user };
}

describe("vouchers", () => {
  it("posts a receipt: cash debited, counter credited, numbered by the server", async () => {
    const { srv, user } = await open("سند قبض");
    await user.type(screen.getByLabelText("حساب الصندوق أو البنك"), "1101");
    await user.type(screen.getByLabelText("المقبوض من (الحساب المقابل)"), "1201");
    await user.type(screen.getByLabelText("المبلغ"), "١٬٢٥٠٫٥");
    await user.type(screen.getByLabelText("البيان"), "دفعة من أحمد");
    await waitFor(() => expect(screen.getByText("العميل أحمد", { selector: ".acct-name" })).toBeInTheDocument());
    await user.click(screen.getByRole("button", { name: /ترحيل السند/ }));
    expect(await screen.findByRole("status")).toHaveTextContent("رُحِّل سند القبض رقم 1");
    expect(screen.getByRole("status")).toHaveTextContent("1,250.50");
    const post = srv.calls.find((c) => c.path === "/vouchers/receipt")!;
    expect(post.body).toMatchObject({ cash_account: "1101", counter_account: "1201", amount: "1250.50", memo: "دفعة من أحمد" });
    expect(screen.getByLabelText("المبلغ")).toBeDisabled();

    // A new voucher keeps the cash account and clears the rest.
    await user.click(screen.getByRole("button", { name: /سند جديد/ }));
    expect(screen.getByLabelText("حساب الصندوق أو البنك")).toHaveValue("1101");
    expect(screen.getByLabelText("المقبوض من (الحساب المقابل)")).toHaveValue("");
    await user.type(screen.getByLabelText("المقبوض من (الحساب المقابل)"), "1201");
    await user.type(screen.getByLabelText("المبلغ"), "10");
    await user.click(screen.getByRole("button", { name: /ترحيل السند/ }));
    expect(await screen.findByRole("status")).toHaveTextContent("رُحِّل سند القبض رقم 2");
  });

  it("posts a payment to the payment endpoint with its own numbering", async () => {
    const { srv, user } = await open("سند صرف");
    await user.type(screen.getByLabelText("حساب الصندوق أو البنك"), "1101");
    await user.type(screen.getByLabelText("المصروف إلى (الحساب المقابل)"), "51");
    await user.type(screen.getByLabelText("المبلغ"), "3000");
    await user.click(screen.getByRole("button", { name: /ترحيل السند/ }));
    expect(await screen.findByRole("status")).toHaveTextContent("رُحِّل سند الصرف رقم 1");
    expect(srv.calls.find((c) => c.path === "/vouchers/payment")!.body).toMatchObject({ cash_account: "1101", counter_account: "51", amount: "3000.00" });
  });

  it("checks the form before sending anything", async () => {
    const { srv, user } = await open("سند قبض");
    await user.click(screen.getByRole("button", { name: /ترحيل السند/ }));
    expect(screen.getAllByText("اختر الحساب")).toHaveLength(2);
    expect(screen.getByText("أدخل مبلغًا أكبر من صفر")).toBeInTheDocument();
    await user.type(screen.getByLabelText("حساب الصندوق أو البنك"), "1");
    await user.type(screen.getByLabelText("المقبوض من (الحساب المقابل)"), "1101");
    await user.type(screen.getByLabelText("المبلغ"), "0");
    expect(screen.getByText("حساب مجموعة لا يقبل قيودًا")).toBeInTheDocument();
    await user.clear(screen.getByLabelText("حساب الصندوق أو البنك"));
    await user.type(screen.getByLabelText("حساب الصندوق أو البنك"), "1101");
    expect(screen.getByText("الحساب المقابل يجب أن يختلف عن حساب الصندوق أو البنك")).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: /ترحيل السند/ }));
    expect(srv.calls.some((c) => c.path.startsWith("/vouchers"))).toBe(false);
  });

  it("disables posting without the journal.post permission", async () => {
    await open("سند صرف", { accounts: CHART, permissions: ["reports.read"] });
    expect(screen.getByRole("button", { name: /ترحيل السند/ })).toBeDisabled();
  });
});
