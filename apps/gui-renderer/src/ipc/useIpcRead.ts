// SPDX-License-Identifier: Apache-2.0
import { useEffect, useState } from "react";
import type { GuiQueryInput, OperationName, QueryResponse, TransportAdapter } from "./types";

export type ReadingPhase = "loading" | "loaded_empty" | "loaded_data" | "error" | "stale";

export type Reading<T> =
  | { state: "loading"; previousData?: T | undefined }
  | {
      state: "error";
      code?: string | undefined;
      message?: string | undefined;
      previousData?: T | undefined;
    }
  | { state: "ready"; data: T };

export function classifyReadingPhase<T>(
  reading: Reading<T>,
  isEmpty: (data: T) => boolean,
): ReadingPhase {
  if (reading.state === "ready") {
    return isEmpty(reading.data) ? "loaded_empty" : "loaded_data";
  }
  if (reading.previousData !== undefined) {
    return "stale";
  }
  return reading.state === "loading" ? "loading" : "error";
}

export function useIpcRead<T>(
  transport: TransportAdapter,
  operation: OperationName,
  request: GuiQueryInput | null,
  read: (value: unknown) => T,
  attempt = 0,
  load?: (
    transport: TransportAdapter,
    request: GuiQueryInput,
    current: () => boolean,
  ) => Promise<QueryResponse>,
): Reading<T> {
  const [settled, setSettled] = useState<{
    request: GuiQueryInput;
    transport: TransportAdapter;
    attempt: number;
    result: Reading<T>;
    lastValid: {
      transport: TransportAdapter;
      operation: OperationName;
      projectId: string | null;
      data: T;
    } | null;
  } | null>(null);

  useEffect(() => {
    if (request === null) {
      return;
    }
    const requested = request;
    const scopeProjectId = requested.project_id ?? null;
    let current = true;
    function finish(result: Reading<T>) {
      if (!current) {
        return;
      }
      setSettled((prev) => {
        const preserved =
          prev?.lastValid &&
          prev.lastValid.transport === transport &&
          prev.lastValid.operation === operation &&
          prev.lastValid.projectId === scopeProjectId
            ? prev.lastValid
            : null;
        const lastValid =
          result.state === "ready"
            ? { transport, operation, projectId: scopeProjectId, data: result.data }
            : preserved;
        return {
          request: requested,
          transport,
          attempt,
          result,
          lastValid,
        };
      });
    }
    const response = load
      ? load(transport, request, () => current)
      : transport.executeQuery(operation, request);
    void response.then(
      ({ result }) => {
        try {
          finish({ state: "ready", data: read(result) });
        } catch (err) {
          finish({
            state: "error",
            message: err instanceof Error ? err.message : "Projection IPC illisible",
          });
        }
      },
      (error: unknown) => {
        const code =
          error && typeof error === "object" && "code" in error && typeof error.code === "string"
            ? error.code
            : undefined;
        const message =
          error instanceof Error
            ? error.message
            : error &&
                typeof error === "object" &&
                "message" in error &&
                typeof error.message === "string"
              ? error.message
              : undefined;
        finish({ state: "error", ...(code ? { code } : {}), ...(message ? { message } : {}) });
      },
    );
    return () => {
      current = false;
    };
  }, [attempt, operation, read, request, transport, load]);

  const currentProjectId = request?.project_id ?? null;
  const previousData =
    settled?.lastValid &&
    settled.lastValid.transport === transport &&
    settled.lastValid.operation === operation &&
    settled.lastValid.projectId === currentProjectId
      ? settled.lastValid.data
      : undefined;

  if (
    settled === null ||
    settled.request !== request ||
    settled.transport !== transport ||
    settled.attempt !== attempt
  ) {
    return previousData !== undefined ? { state: "loading", previousData } : { state: "loading" };
  }

  if (settled.result.state === "error" && previousData !== undefined) {
    return {
      ...settled.result,
      previousData,
    };
  }
  return settled.result;
}
