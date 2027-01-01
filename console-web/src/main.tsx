import { StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { Toaster } from "sonner";
import App from "./App";
import { applyDesktopDocumentFlags } from "./desktop";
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

const container = document.getElementById("root");
if (!container) {
  throw new Error("root element missing");
}
createRoot(container).render(
  <StrictMode>
    <QueryClientProvider client={queryClient}>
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
              fontSize: "10px",
              boxShadow: "0 16px 40px rgba(0, 0, 0, 0.5)",
            },
          }}
        />
      </TooltipProvider>
    </QueryClientProvider>
  </StrictMode>,
);
