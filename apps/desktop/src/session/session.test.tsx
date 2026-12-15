import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it } from "vitest";
import { fakeServer } from "../test/fakeServer";
import { renderApp } from "../test/renderApp";

async function signIn(user: ReturnType<typeof userEvent.setup>, password = "secret-password") {
  await user.type(screen.getByLabelText("اسم المستخدم"), "admin");
  await user.type(screen.getByLabelText("كلمة المرور"), password);
  await user.click(screen.getByRole("button", { name: /دخول/ }));
}

describe("login", () => {
  it("signs in and shows the shell with the user and server", async () => {
    const srv = fakeServer();
    const user = userEvent.setup();
    renderApp(srv.fetch);
    await signIn(user);
    expect(await screen.findByRole("menubar")).toBeInTheDocument();
    expect(screen.getByText("admin")).toBeInTheDocument();
    expect(screen.getByText("http://127.0.0.1:8080")).toBeInTheDocument();
    expect(localStorage.getItem("erp.server")).toBe("http://127.0.0.1:8080");
    // The token is never persisted.
    expect(Object.values(localStorage).some((v) => String(v).startsWith("tok-"))).toBe(false);
  });

  it("shows the server message on a wrong password and stays on the login screen", async () => {
    const srv = fakeServer();
    const user = userEvent.setup();
    renderApp(srv.fetch);
    await signIn(user, "wrong");
    expect(await screen.findByRole("alert")).toHaveTextContent("غير مصرح");
    expect(screen.getByLabelText("كلمة المرور")).toHaveValue("");
    expect(screen.queryByRole("menubar")).not.toBeInTheDocument();
  });

  it("validates input before calling the server", async () => {
    const srv = fakeServer();
    const user = userEvent.setup();
    renderApp(srv.fetch);
    await user.click(screen.getByRole("button", { name: /دخول/ }));
    expect(screen.getByRole("alert")).toHaveTextContent("أدخل اسم المستخدم وكلمة المرور");
    await user.clear(screen.getByLabelText("عنوان الخادم"));
    await user.type(screen.getByLabelText("عنوان الخادم"), "127.0.0.1:8080");
    await signIn(user);
    expect(screen.getByRole("alert")).toHaveTextContent("http://");
    expect(srv.calls).toHaveLength(0);
  });

  it("reports an unreachable server", async () => {
    const user = userEvent.setup();
    renderApp(async () => {
      throw new TypeError("Failed to fetch");
    });
    await signIn(user);
    expect(await screen.findByRole("alert")).toHaveTextContent("تعذّر الاتصال بالخادم");
  });

  it("disables the submit button while the request runs", async () => {
    let release!: () => void;
    const srv = fakeServer();
    const gate = new Promise<void>((r) => (release = r));
    const user = userEvent.setup();
    renderApp(async (i, init) => {
      await gate;
      return srv.fetch(i, init);
    });
    await signIn(user);
    expect(screen.getByRole("button", { name: /جارٍ الدخول/ })).toBeDisabled();
    release();
    expect(await screen.findByRole("menubar")).toBeInTheDocument();
  });
});

describe("logout and expiry", () => {
  it("logs out from the toolbar and drops open screens", async () => {
    const srv = fakeServer();
    const user = userEvent.setup();
    renderApp(srv.fetch);
    await signIn(user);
    await user.click(await screen.findByRole("button", { name: "قيد يومية" }));
    expect(screen.getByRole("tab", { name: /قيد يومية/ })).toBeInTheDocument();
    await user.click(screen.getByRole("button", { name: "تسجيل الخروج" }));
    expect(screen.getByRole("heading", { name: "تسجيل الدخول" })).toBeInTheDocument();
    await signIn(user);
    await screen.findByRole("menubar");
    expect(screen.queryByRole("tab")).not.toBeInTheDocument();
  });

  it("returns to login with a notice when the server rejects the token", async () => {
    const srv = fakeServer();
    const user = userEvent.setup();
    renderApp(srv.fetch);
    await signIn(user);
    await user.click(await screen.findByRole("button", { name: "شجرة الحسابات" }));
    srv.expireSession();
    await user.click(screen.getByRole("button", { name: "تحديث" }));
    await waitFor(() => expect(screen.getByRole("status")).toHaveTextContent("انتهت الجلسة"));
    expect(screen.queryByRole("menubar")).not.toBeInTheDocument();
  });
});
