import { screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { fakeServer } from "../test/fakeServer";
import { renderApp } from "../test/renderApp";

async function enter() {
  const user = userEvent.setup();
  renderApp(fakeServer().fetch);
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), "secret-password");
  await user.click(screen.getByRole("button", { name: /دخول/ }));
  await screen.findByRole("menubar");
  return user;
}

describe("shell", () => {
  it("opens screens from menus, reuses an open tab and closes tabs", async () => {
    const user = await enter();
    await user.click(screen.getByRole("button", { name: "التقارير" }));
    await user.click(within(screen.getByRole("menu")).getByRole("menuitem", { name: /ميزان المراجعة/ }));
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "قيد يومية" }));
    await user.click(screen.getByRole("button", { name: "ميزان المراجعة" }));
    const tabs = screen.getAllByRole("tab");
    expect(tabs).toHaveLength(2);
    expect(screen.getByRole("tab", { name: /ميزان المراجعة/ })).toHaveAttribute("aria-selected", "true");
    await user.click(screen.getByRole("button", { name: "إغلاق التبويب: ميزان المراجعة" }));
    expect(screen.getAllByRole("tab")).toHaveLength(1);
    expect(screen.getByRole("tab", { name: /قيد يومية/ })).toHaveAttribute("aria-selected", "true");
  });

  it("closes an open menu with Escape", async () => {
    const user = await enter();
    await user.click(screen.getByRole("button", { name: "ملف" }));
    expect(screen.getByRole("menu")).toBeInTheDocument();
    await user.keyboard("{Escape}");
    expect(screen.queryByRole("menu")).not.toBeInTheDocument();
  });

  it("shows the about dialog", async () => {
    const user = await enter();
    await user.click(screen.getByRole("button", { name: "مساعدة" }));
    await user.click(screen.getByRole("menuitem", { name: /حول البرنامج/ }));
    expect(screen.getByRole("dialog")).toHaveTextContent("سهل ERP");
  });
});
