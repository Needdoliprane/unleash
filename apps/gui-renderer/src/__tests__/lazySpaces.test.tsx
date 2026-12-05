// SPDX-License-Identifier: Apache-2.0

import { Suspense } from "react";
import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import { ConnectorsSpace } from "../spaces/lazySpaces";
import { FixtureTransport } from "../test/fixtureTransport";

const loaded = vi.hoisted(() => ({ connectors: 0 }));

vi.mock("../spaces/ConnectorsSpace", () => {
  loaded.connectors += 1;
  return {
    ConnectorsSpace: ({ projectId }: { projectId: string | null }) => (
      <h2>Connecteurs {projectId}</h2>
    ),
  };
});

describe("F-04 / T-F014-011 — ouverture différée des espaces", () => {
  it("charge au premier usage, conserve le focus et transmet le projet courant après retour", async () => {
    const user = userEvent.setup();
    const transport = new FixtureTransport({});
    const space = (projectId: string) => (
      <>
        <button>Navigation</button>
        <Suspense fallback={<p role="status">Ouverture de l’espace…</p>}>
          <ConnectorsSpace transport={transport} projectId={projectId} />
        </Suspense>
      </>
    );
    expect(loaded.connectors).toBe(0);
    const view = render(<button>Navigation</button>);
    await user.tab();
    const navigation = screen.getByRole("button", { name: "Navigation" });
    expect(navigation).toHaveFocus();
    view.rerender(space("Projet Alpha"));
    expect(await screen.findByRole("heading", { name: "Connecteurs Projet Alpha" })).toBeVisible();
    expect(navigation).toHaveFocus();
    expect(loaded.connectors).toBe(1);
    view.rerender(<button>Navigation</button>);
    view.rerender(space("Projet Beta"));
    expect(await screen.findByRole("heading", { name: "Connecteurs Projet Beta" })).toBeVisible();
    expect(loaded.connectors).toBe(1);
  });
});
