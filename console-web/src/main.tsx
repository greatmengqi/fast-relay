import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Toaster } from "sonner";
import App from "./App";
import { applyDesktopDocumentFlags } from "./desktop";
import { I18nProvider, detectLocale, translate } from "./i18n";
import { TooltipProvider } from "./components/ui/tooltip";
import "./styles.css";

const queryClient = new QueryClient({
  defaultOptions: {
    queries: {
      refetchOnWindowFocus: false,
      staleTime: 0,
    },
  },
});

applyDesktopDocumentFlags();
const initialLocale = detectLocale();
document.documentElement.lang = initialLocale;
document.title = translate(initialLocale, "app.documentTitle");

const container = document.getElementById("root");
if (!container) {
  throw new Error("root element missing");
}
createRoot(container).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
      <I18nProvider>
        <TooltipProvider delayDuration={220}>
          <App />
          <Toaster
            theme="dark"
            position="top-center"
            offset={68}
            toastOptions={{
              style: {
                background: "#0b1422",
                border: "1px solid #1d3a34",
                color: "#a7f3d0",
                fontFamily:
                  '"JetBrains Mono", "SFMono-Regular", ui-monospace, Menlo, Consolas, monospace',
                fontSize: "13.5px",
                boxShadow: "0 16px 40px rgba(0, 0, 0, 0.5)",
              },
            }}
          />
        </TooltipProvider>
      </I18nProvider>
    </QueryClientProvider>
  </StrictMode>,
);
