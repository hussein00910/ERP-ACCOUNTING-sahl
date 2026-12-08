import { BanknoteArrowDown, BanknoteArrowUp, ListTree, NotebookPen, Scale } from "lucide-react";
import { registerScreen } from "../shell/registry";
import { ChartScreen } from "./chart/ChartScreen";
import { JournalScreen } from "./journal/JournalScreen";
import { TrialBalanceScreen } from "./trial/TrialBalanceScreen";
import { PaymentScreen, ReceiptScreen } from "./vouchers/VoucherScreen";

registerScreen({ id: "chart", titleKey: "screen.chart", icon: ListTree, menu: "accounts", toolbar: true, component: ChartScreen });
registerScreen({ id: "journal", titleKey: "screen.journal", icon: NotebookPen, menu: "accounts", toolbar: true, component: JournalScreen });
registerScreen({ id: "receipt", titleKey: "screen.receipt", icon: BanknoteArrowDown, menu: "accounts", toolbar: true, component: ReceiptScreen });
registerScreen({ id: "payment", titleKey: "screen.payment", icon: BanknoteArrowUp, menu: "accounts", toolbar: true, component: PaymentScreen });
registerScreen({ id: "trial-balance", titleKey: "screen.trialBalance", icon: Scale, menu: "reports", toolbar: true, component: TrialBalanceScreen });
