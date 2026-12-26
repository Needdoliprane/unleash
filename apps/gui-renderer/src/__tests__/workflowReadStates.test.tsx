// SPDX-License-Identifier: Apache-2.0
// T-F014-008. Relecture d’une projection, arrêt et remplacement en mémoire.
import { act, renderHook } from "@testing-library/react";
import { expect, it, vi } from "vitest";
import { FixtureTransport } from "../test/fixtureTransport";
import { classifyReadingPhase, useIpcRead, type Reading } from "../ipc/useIpcRead";
import type { GuiQueryInput, QueryResponse } from "../ipc/types";
const a = { project_id: "a", payload: { id: "a" } };
const b = { project_id: "b", payload: { id: "b" } };
const response = (result: unknown): QueryResponse => ({
  request_id: "lecture",
  watermark: null,
  result,
});
const read = (value: unknown) => {
  if (typeof value !== "string") throw new Error("forme inattendue");
  return value;
};
type Props = { transport: FixtureTransport; request: GuiQueryInput | null; attempt: number };
const useData = ({ transport, request, attempt }: Props) =>
  useIpcRead(transport, "ListWorkflows", request, read, attempt);
const phase = (value: Reading<string>) => classifyReadingPhase(value, (x) => x.length === 0);
const flush = () =>
  act(async () => {
    await Promise.resolve();
  });
it("marque la dernière donnée quand une relecture échoue et la remplace ensuite", async () => {
  let attempt = 0;
  const transport = new FixtureTransport({
    queries: {
      ListWorkflows: () => {
        if (attempt === 1)
          return Promise.reject(Object.assign(new Error("Page différée"), { code: "Pending" }));
        if (attempt === 2) return response(null);
        return response(attempt === 0 ? "Recueil" : "Livre");
      },
    },
  });
  const view = renderHook(useData, { initialProps: { transport, request: a, attempt } });
  expect(phase(view.result.current)).toBe("loading");
  await flush();
  expect(view.result.current).toEqual({ state: "ready", data: "Recueil" });
  expect(phase(view.result.current)).toBe("loaded_data");
  view.rerender({ transport, request: a, attempt: ++attempt });
  expect(phase(view.result.current)).toBe("stale");
  await flush();
  expect(view.result.current, "message et dernière donnée").toEqual({
    state: "error",
    code: "Pending",
    message: "Page différée",
    previousData: "Recueil",
  });
  expect(phase(view.result.current)).toBe("stale");
  view.rerender({ transport, request: a, attempt: ++attempt });
  await flush();
  expect(view.result.current).toEqual({
    state: "error",
    message: "forme inattendue",
    previousData: "Recueil",
  });
  view.rerender({ transport, request: a, attempt: ++attempt });
  await flush();
  expect(view.result.current).toEqual({ state: "ready", data: "Livre" });
});
it("une réponse tardive de la vue précédente ne remplace jamais le projet affiché", async () => {
  let resolve!: (r: QueryResponse) => void;
  const old = new Promise<QueryResponse>((ok) => {
    resolve = ok;
  });
  const transport = new FixtureTransport({
    queries: { ListWorkflows: (r) => (r.project_id === "a" ? old : response("Récent")) },
  });
  const view = renderHook(useData, { initialProps: { transport, request: a, attempt: 0 } });
  view.rerender({ transport, request: b, attempt: 0 });
  await flush();
  expect(view.result.current).toEqual({ state: "ready", data: "Récent" });
  await act(async () => {
    resolve(response("Ancien"));
    await old;
  });
  expect(view.result.current).toEqual({ state: "ready", data: "Récent" });
});
it("une lecture vide est acquise, un autre transport ou projet ne conserve pas sa valeur", async () => {
  const transport = new FixtureTransport({ queries: { ListWorkflows: response("") } });
  const props: Props = { transport, request: null, attempt: 0 };
  const view = renderHook(useData, { initialProps: props });
  expect(transport.queries("ListWorkflows")).toHaveLength(0);
  view.rerender({ ...props, request: { project_id: null, payload: {} } });
  await flush();
  expect(phase(view.result.current)).toBe("loaded_empty");
  transport.hold("ListWorkflows");
  view.rerender({ ...props, request: b });
  expect(view.result.current).toEqual({ state: "loading" });
  await act(() => transport.release("ListWorkflows"));
  expect(phase(view.result.current)).toBe("loaded_empty");
  const other = new FixtureTransport({
    queries: { ListWorkflows: () => Promise.reject(new Error("Indisponible")) },
  });
  view.rerender({ transport: other, request: b, attempt: 0 });
  expect(view.result.current).toEqual({ state: "loading" });
  await flush();
  expect(view.result.current).toEqual({ state: "error", message: "Indisponible" });
  expect(phase(view.result.current)).toBe("error");
});

it("distingue les formes rejetées avec ou sans code et conserve seulement le message du lecteur", async () => {
  const next = vi
    .fn<() => Promise<QueryResponse>>()
    .mockRejectedValueOnce({ code: "Pending", message: "Rapport retardé" })
    .mockRejectedValueOnce({ message: 17 })
    .mockRejectedValueOnce({ cause: "lecture" })
    .mockRejectedValueOnce("incident")
    .mockRejectedValueOnce(null);
  const transport = new FixtureTransport({ queries: { ListWorkflows: () => next() } });
  const view = renderHook(useData, { initialProps: { transport, request: a, attempt: 0 } });
  await flush();
  expect(view.result.current).toEqual({
    state: "error",
    code: "Pending",
    message: "Rapport retardé",
  });
  for (const attempt of [1, 2, 3, 4]) {
    view.rerender({ transport, request: a, attempt });
    await flush();
    expect(view.result.current).toEqual({ state: "error" });
  }
  expect(next).toHaveBeenCalledTimes(5);
});
