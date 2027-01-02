import { render } from "@testing-library/react";
import type { ReactElement } from "react";
import { I18nProvider } from "../../src/i18n";

export function renderWithI18n(ui: ReactElement, locale: "en" | "zh-CN" = "en") {
  window.localStorage.setItem("fast-relay.console.locale.v1", locale);
  return render(<I18nProvider>{ui}</I18nProvider>);
}
