import { Construction } from "lucide-react";
import { useI18n } from "../i18n/I18n";

export function Placeholder() {
  const { t } = useI18n();
  return (
    <div className="placeholder">
      <Construction size={40} strokeWidth={1.4} aria-hidden />
      <p>{t("screen.soon")}</p>
    </div>
  );
}
