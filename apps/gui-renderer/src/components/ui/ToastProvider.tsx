// SPDX-License-Identifier: Apache-2.0

import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useRef,
  useState,
} from "react";
import type { ReactNode } from "react";
import { AlertCircle, CheckCircle2, Info, X } from "lucide-react";

export type ToastTone = "info" | "success" | "attention" | "danger";

export type ToastInput = {
  readonly title: string;
  readonly description?: string;
  readonly tone?: ToastTone;
  readonly durationMs?: number;
};

type ToastItem = ToastInput & {
  readonly id: number;
  readonly tone: ToastTone;
};

type ToastContextValue = {
  readonly notify: (toast: ToastInput) => void;
};

const ToastContext = createContext<ToastContextValue>({
  notify: () => {},
});

export function useToast(): ToastContextValue {
  return useContext(ToastContext);
}

export function ToastProvider({ children }: { readonly children: ReactNode }) {
  const [items, setItems] = useState<readonly ToastItem[]>([]);
  const nextIdRef = useRef(1);
  const timersRef = useRef<Map<number, number>>(new Map());

  const dismiss = useCallback((id: number) => {
    const timer = timersRef.current.get(id);
    if (timer !== undefined) {
      window.clearTimeout(timer);
      timersRef.current.delete(id);
    }
    setItems((current) => current.filter((item) => item.id !== id));
  }, []);

  const notify = useCallback(
    (input: ToastInput) => {
      const id = nextIdRef.current;
      nextIdRef.current += 1;
      const tone: ToastTone = input.tone ?? "info";
      const durationMs = input.durationMs ?? 3400;
      setItems((current) => [...current.slice(-3), { ...input, id, tone }]);
      if (typeof window !== "undefined" && durationMs > 0) {
        const timer = window.setTimeout(() => {
          dismiss(id);
        }, durationMs);
        timersRef.current.set(id, timer);
      }
    },
    [dismiss],
  );

  useEffect(() => {
    const timers = timersRef.current;
    return () => {
      for (const timer of timers.values()) {
        window.clearTimeout(timer);
      }
      timers.clear();
    };
  }, []);

  const value = useMemo<ToastContextValue>(() => ({ notify }), [notify]);

  return (
    <ToastContext.Provider value={value}>
      {children}
      {items.length > 0 ? (
        <div
          className="ui-toast-viewport"
          aria-live="polite"
          aria-atomic="false"
          data-testid="toast-viewport"
        >
          {items.map((item) => (
            <div key={item.id} className="ui-toast" data-tone={item.tone} role="status">
              <span className="ui-toast-icon" aria-hidden="true">
                {item.tone === "success" ? (
                  <CheckCircle2 size={16} strokeWidth={1.85} />
                ) : item.tone === "danger" || item.tone === "attention" ? (
                  <AlertCircle size={16} strokeWidth={1.85} />
                ) : (
                  <Info size={16} strokeWidth={1.85} />
                )}
              </span>
              <div className="ui-toast-body">
                <strong>{item.title}</strong>
                {item.description ? <span>{item.description}</span> : null}
              </div>
              <button
                type="button"
                className="ui-toast-close"
                aria-label="Fermer la notification"
                onClick={() => {
                  dismiss(item.id);
                }}
              >
                <X size={14} strokeWidth={1.85} aria-hidden="true" />
              </button>
            </div>
          ))}
        </div>
      ) : null}
    </ToastContext.Provider>
  );
}
