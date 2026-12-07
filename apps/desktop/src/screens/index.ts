import { ListTree, NotebookPen, Scale } from "lucide-react";
import { registerScreen } from "../shell/registry";
import { ChartScreen } from "./chart/ChartScreen";
import { JournalScreen } from "./journal/JournalScreen";
import { Placeholder } from "./Placeholder";

registerScreen({ id: "chart", titleKey: "screen.chart", icon: ListTree, menu: "accounts", toolbar: true, component: ChartScreen });
registerScreen({ id: "journal", titleKey: "screen.journal", icon: NotebookPen, menu: "accounts", toolbar: true, component: JournalScreen });
// The trial balance is built in the next task; until then it opens a placeholder.
registerScreen({ id: "trial-balance", titleKey: "screen.trialBalance", icon: Scale, menu: "reports", toolbar: true, component: Placeholder });
