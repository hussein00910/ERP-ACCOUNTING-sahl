import { ListTree, NotebookPen, Scale } from "lucide-react";
import { registerScreen } from "../shell/registry";
import { ChartScreen } from "./chart/ChartScreen";
import { Placeholder } from "./Placeholder";

registerScreen({ id: "chart", titleKey: "screen.chart", icon: ListTree, menu: "accounts", toolbar: true, component: ChartScreen });
// Journal entry and trial balance are built in the next tasks; until then they open a placeholder.
registerScreen({ id: "journal", titleKey: "screen.journal", icon: NotebookPen, menu: "accounts", toolbar: true, component: Placeholder });
registerScreen({ id: "trial-balance", titleKey: "screen.trialBalance", icon: Scale, menu: "reports", toolbar: true, component: Placeholder });
