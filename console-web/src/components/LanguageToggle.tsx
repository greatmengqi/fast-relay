import { useI18n } from "../i18n";
import { cn } from "../lib/utils";

interface LanguageToggleProps {
  className?: string;
  compact?: boolean;
}

export function LanguageToggle({ className, compact = false }: LanguageToggleProps) {
  const { locale, setLocale, t } = useI18n();
  return (
    <div
      className={cn("lang-toggle", compact && "compact", className)}
      role="group"
      aria-label={t("language.label")}
    >
      <button
        type="button"
        className={cn("lang-option", locale === "zh-CN" && "active")}
        aria-pressed={locale === "zh-CN"}
        aria-label={t("language.switchToChinese")}
        title={t("language.switchToChinese")}
        onClick={() => setLocale("zh-CN")}
      >
        中文
      </button>
      <button
        type="button"
        className={cn("lang-option", locale === "en" && "active")}
        aria-pressed={locale === "en"}
        aria-label={t("language.switchToEnglish")}
        title={t("language.switchToEnglish")}
        onClick={() => setLocale("en")}
      >
        EN
      </button>
    </div>
  );
}
