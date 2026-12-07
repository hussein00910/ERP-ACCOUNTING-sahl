import { ListTree, NotebookPen, Scale } from "lucide-react";
import { registerScreen } from "../shell/registry";
import { ChartScreen } from "./chart/ChartScreen";
import { JournalScreen } from "./journal/JournalScreen";
import { TrialBalanceScreen } from "./trial/TrialBalanceScreen";

registerScreen({ id: "chart", titleKey: "screen.chart", icon: ListTree, menu: "accounts", toolbar: true, component: ChartScreen });
registerScreen({ id: "journal", titleKey: "screen.journal", icon: NotebookPen, menu: "accounts", toolbar: true, component: JournalScreen });
registerScreen({ id: "trial-balance", titleKey: "screen.trialBalance", icon: Scale, menu: "reports", toolbar: true, component: TrialBalanceScreen });
