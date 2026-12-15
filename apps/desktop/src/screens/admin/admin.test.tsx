import { screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { fakeServer, type FakeServerOptions } from "../../test/fakeServer";
import { renderApp } from "../../test/renderApp";

const ADMIN = ["accounts.write", "journal.post", "reports.read", "users.manage", "audit.read"];

async function login(opts: FakeServerOptions = { permissions: ADMIN }) {
  const srv = fakeServer(opts);
  const user = userEvent.setup();
  renderApp(srv.fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  await screen.findByRole("menubar");
  return { srv, user };
}

async function openFromAdminMenu(user: ReturnType<typeof userEvent.setup>, item: string) {
  await user.click(screen.getByRole("button", { name: "الإدارة" }));
  await user.click(screen.getByRole("menuitem", { name: item }));
}

describe("users and permissions", () => {
  it("shows the signed-in user's role in the status bar", async () => {
    await login();
    expect(screen.getByText(/مدير النظام/, { selector: ".statusbar span" })).toBeInTheDocument();
  });

  it("hides the administration menu without the permissions", async () => {
    await login({ permissions: ["journal.post", "reports.read"] });
    expect(screen.queryByRole("button", { name: "الإدارة" })).not.toBeInTheDocument();
  });

  it("adds a user after checking the fields locally", async () => {
    const { srv, user } = await login();
    await openFromAdminMenu(user, "المستخدمون والصلاحيات");
    const panel = await screen.findByRole("tabpanel", { name: "المستخدمون والصلاحيات" });
    await within(panel).findByText("admin");

    await user.type(within(panel).getByLabelText("اسم المستخدم"), "ab");
    await user.type(within(panel).getByLabelText("كلمة المرور"), "short");
    await user.click(within(panel).getByRole("button", { name: /إضافة مستخدم/ }));
    expect(within(panel).getByText("اسم المستخدم من 3 إلى 64 حرفًا بلا مسافات")).toBeInTheDocument();
    expect(within(panel).getByText("كلمة المرور 12 حرفًا على الأقل")).toBeInTheDocument();
    expect(srv.calls.some((c) => c.path === "/users" && c.method === "POST")).toBe(false);

    await user.clear(within(panel).getByLabelText("اسم المستخدم"));
    await user.type(within(panel).getByLabelText("اسم المستخدم"), "سارة");
    await user.clear(within(panel).getByLabelText("كلمة المرور"));
    await user.type(within(panel).getByLabelText("كلمة المرور"), "a-strong-pass-1");
    await user.click(within(panel).getByRole("button", { name: /إضافة مستخدم/ }));
    expect(await within(panel).findByRole("status")).toHaveTextContent("أُضيف المستخدم: سارة");
    expect(await within(panel).findByText("سارة")).toBeInTheDocument();
    expect(srv.users.find((u) => u.username === "سارة")).toMatchObject({ role: "accountant", active: true });
  });

  it("shows the server's reason when the last admin would be suspended", async () => {
    const { user } = await login();
    await openFromAdminMenu(user, "المستخدمون والصلاحيات");
    const panel = await screen.findByRole("tabpanel", { name: "المستخدمون والصلاحيات" });
    await user.click(await within(panel).findByRole("button", { name: "إيقاف: admin" }));
    await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "نعم" }));
    expect(await within(panel).findByRole("alert")).toHaveTextContent("يجب أن يبقى مستخدم نشط واحد على الأقل");
  });

  it("suspends, reactivates and changes a password", async () => {
    const { srv, user } = await login();
    srv.users.push({ id: 2, username: "huda", role: "accountant", active: true, created_at: "2026-12-02T08:00:00Z", password: "x" });
    await openFromAdminMenu(user, "المستخدمون والصلاحيات");
    const panel = await screen.findByRole("tabpanel", { name: "المستخدمون والصلاحيات" });
    await user.click(await within(panel).findByRole("button", { name: "إيقاف: huda" }));
    await user.click(within(screen.getByRole("dialog")).getByRole("button", { name: "نعم" }));
    await within(panel).findByRole("button", { name: "تفعيل: huda" });
    expect(srv.users[1]!.active).toBe(false);

    await user.click(within(panel).getByRole("button", { name: "تغيير كلمة المرور: huda" }));
    const dialog = screen.getByRole("dialog");
    await user.type(within(dialog).getByLabelText("كلمة المرور الجديدة"), "brand-new-pass-1");
    await user.click(within(dialog).getByRole("button", { name: "حفظ" }));
    await waitFor(() => expect(srv.users[1]!.password).toBe("brand-new-pass-1"));
    expect(screen.queryByRole("dialog")).not.toBeInTheDocument();

    await user.selectOptions(within(panel).getByLabelText("الدور: huda"), "admin");
    await waitFor(() => expect(srv.users[1]!.role).toBe("admin"));
  });

  it("pages through the activity log", async () => {
    const { srv, user } = await login();
    for (const name of ["one-user", "two-user", "three-user"]) {
      srv.audit.push({ id: srv.audit.length + 1, at: "2026-12-11T09:30:00Z", user_id: 1, action: "user.create", target_type: "user", target_id: null, details: { username: name } });
    }
    await openFromAdminMenu(user, "سجل العمليات");
    const panel = await screen.findByRole("tabpanel", { name: "سجل العمليات" });
    expect(await within(panel).findByText(/three-user/)).toBeInTheDocument();
    expect(within(panel).queryByText(/one-user/)).not.toBeInTheDocument();
    expect(within(panel).getAllByText("إضافة مستخدم").length).toBeGreaterThan(0);
    await user.click(within(panel).getByRole("button", { name: /عرض الأقدم/ }));
    expect(await within(panel).findByText(/one-user/)).toBeInTheDocument();
    expect(within(panel).queryByRole("button", { name: /عرض الأقدم/ })).not.toBeInTheDocument();
  });
});
