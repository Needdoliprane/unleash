// SPDX-License-Identifier: Apache-2.0

import { fireEvent, render, screen, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { useState, type ComponentProps } from "react";
import { describe, expect, it, vi } from "vitest";
import { SmartField, type SmartFieldOption } from "../components/SmartField";

const PROJECTS: readonly SmartFieldOption[] = [
  { value: "project-north", label: "Atlas", description: "Équipe Nord", keywords: ["alpha"] },
  {
    value: "project-south",
    label: "Atlas",
    description: "Équipe Sud",
    keywords: ["beta", "publication-2026"],
  },
  { value: "project-east", label: "Orion", description: "Équipe Est" },
];

function ProjectField({
  initialValue = "",
  onValueChange,
  ...props
}: Partial<ComponentProps<typeof SmartField>> & { initialValue?: string }) {
  const [value, setValue] = useState(initialValue);
  return (
    <SmartField
      label="Projet"
      options={PROJECTS}
      {...props}
      value={value}
      onValueChange={(next) => {
        setValue(next);
        onValueChange?.(next);
      }}
    />
  );
}

// Comportements de composant liés à T-F014-010 / AC-F014-010 / REQ-UI-010.
describe("SmartField", () => {
  it("filtre les noms homonymes par leur description accentuée et sélectionne au clavier", async () => {
    const user = userEvent.setup();
    const onValueChange = vi.fn();
    render(<ProjectField onValueChange={onValueChange} />);

    await user.tab();
    const input = screen.getByRole("combobox", { name: "Projet" });
    expect(input).toHaveFocus();
    await user.type(input, "equipe sud");

    const listbox = screen.getByRole("listbox");
    expect(within(listbox).getAllByRole("option")).toHaveLength(1);
    expect(within(listbox).getByText("Équipe Sud")).toBeVisible();
    expect(onValueChange).not.toHaveBeenCalled();

    await user.keyboard("{ArrowDown}{Enter}");
    expect(onValueChange).toHaveBeenCalledExactlyOnceWith("project-south");
    expect(input).toHaveValue("Atlas");
    expect(input).toHaveFocus();
  });

  it("cherche aussi les références déclarées et annule une recherche sans changer la cible", async () => {
    const user = userEvent.setup();
    const onValueChange = vi.fn();
    render(<ProjectField initialValue="project-east" onValueChange={onValueChange} />);

    const input = screen.getByRole("combobox", { name: "Projet" });
    await user.clear(input);
    await user.type(input, "alpha");
    const listbox = screen.getByRole("listbox");
    expect(within(listbox).getByText("Équipe Nord")).toBeVisible();
    expect(within(listbox).queryByText("Équipe Sud")).toBeNull();

    // FIAB-1611: la seconde référence déclarée dans keywords doit aussi filtrer sans auto-sélection.
    await user.clear(input);
    await user.type(input, "publication-2026");
    const filtered = screen.getByRole("listbox");
    expect(
      within(filtered).queryByText("Équipe Sud")?.textContent,
      "FIAB-1611 / T10-01: correspondance sur la seconde référence",
    ).toBe("Équipe Sud");
    expect(within(filtered).getAllByRole("option")).toHaveLength(1);
    expect(onValueChange).not.toHaveBeenCalled();

    await user.clear(input);
    await user.type(input, "Aucune correspondance");
    expect(screen.getByText("Aucun résultat.")).toBeVisible();
    await user.keyboard("{Escape}");

    expect(screen.queryByRole("listbox")).toBeNull();
    expect(input).toHaveValue("Orion");
    expect(onValueChange).not.toHaveBeenCalled();
  });

  it("affiche un choix présélectionné dès réception de ses options", () => {
    const onValueChange = vi.fn();
    const view = render(
      <SmartField label="Projet" options={[]} value="project-east" onValueChange={onValueChange} />,
    );
    const input = screen.getByRole("combobox", { name: "Projet" });
    expect(input).toHaveValue("");

    view.rerender(
      <SmartField
        label="Projet"
        options={PROJECTS}
        value="project-east"
        onValueChange={onValueChange}
      />,
    );

    expect(input).toHaveValue("Orion");
    expect(onValueChange).not.toHaveBeenCalled();
  });

  it("soumet la valeur du choix et bloque un champ obligatoire non renseigné", async () => {
    const user = userEvent.setup();
    const submit = vi.fn<(form: HTMLFormElement) => void>();
    render(
      <form
        onSubmit={(event) => {
          event.preventDefault();
          submit(event.currentTarget);
        }}
      >
        <ProjectField name="project_id" required />
        <button type="submit">Appliquer</button>
      </form>,
    );

    await user.click(screen.getByRole("button", { name: "Appliquer" }));
    expect(submit).not.toHaveBeenCalled();

    const input = screen.getByRole("combobox", { name: "Projet" });
    await user.type(input, "Orion");
    await user.keyboard("{ArrowDown}{Enter}");
    await user.click(screen.getByRole("button", { name: "Appliquer" }));

    expect(submit).toHaveBeenCalledTimes(1);
    const form = submit.mock.calls[0]?.[0];
    expect(new FormData(form).get("project_id")).toBe("project-east");
  });

  it("conserve un identifiant sélectionné et permet la saisie libre lorsqu’elle est prévue", async () => {
    const user = userEvent.setup();
    const onValueChange = vi.fn();
    render(
      <ProjectField
        label="Nom de modèle"
        options={[{ value: "model:latest", label: "Modèle Observé" }]}
        initialValue="model:latest"
        allowCustomValue
        onValueChange={onValueChange}
      />,
    );

    const input = screen.getByRole("combobox", { name: "Nom de modèle" });
    await user.click(screen.getByRole("button", { name: "Afficher les choix Nom de modèle" }));
    await user.click(screen.getByRole("option", { name: "Modèle Observé" }));
    expect(onValueChange).not.toHaveBeenCalled();

    await user.clear(input);
    await user.type(input, "personnel:v2");
    expect(onValueChange).toHaveBeenLastCalledWith("personnel:v2");

    await user.keyboard("{Escape}");
    expect(input).toHaveValue("personnel:v2");
    await user.clear(input);
    await user.type(input, "observé");
    await user.keyboard("{ArrowDown}{Enter}");
    expect(onValueChange).toHaveBeenLastCalledWith("model:latest");
    expect(input).toHaveValue("Modèle Observé");
  });

  it("propose l’action de création au clavier une fois la liste vide confirmée", async () => {
    const user = userEvent.setup();
    const onPress = vi.fn();
    const emptyAction = { label: "Créer un projet", onPress };
    const view = render(<ProjectField options={[]} loading emptyAction={emptyAction} />);
    expect(screen.queryByRole("button", { name: "Créer un projet" })).toBeNull();

    view.rerender(<ProjectField options={[]} emptyAction={emptyAction} />);
    await user.tab();
    await user.keyboard("{ArrowDown}");
    expect(screen.getByText("Aucun choix disponible.")).toBeVisible();
    await user.tab();
    expect(screen.getByRole("button", { name: "Créer un projet" })).toHaveFocus();
    await user.keyboard("{Enter}");
    expect(onPress).toHaveBeenCalledTimes(1);
  });

  it("efface une valeur facultative par une action explicite qui garde le focus", async () => {
    const user = userEvent.setup();
    const onValueChange = vi.fn();
    render(<ProjectField initialValue="project-east" clearable onValueChange={onValueChange} />);

    await user.click(screen.getByRole("button", { name: "Effacer Projet" }));

    const input = screen.getByRole("combobox", { name: "Projet" });
    expect(input).toHaveValue("");
    expect(input).toHaveFocus();
    expect(onValueChange).toHaveBeenCalledExactlyOnceWith("");
  });
  it("sélectionne par clic une portée filtrée après défilement sans revenir à la valeur précédente", async () => {
    const user = userEvent.setup();
    const onValueChange = vi.fn();
    render(
      <ProjectField
        label="Portée"
        initialValue="user"
        options={[
          { value: "user", label: "Utilisateur" },
          { value: "project", label: "Projet" },
        ]}
        onValueChange={onValueChange}
      />,
    );
    const input = screen.getByRole("combobox", { name: "Portée" });
    await user.clear(input);
    await user.type(input, "Projet");
    const option = await screen.findByRole("option", { name: "Projet" });
    fireEvent.scroll(screen.getByRole("listbox"));
    await user.click(option);
    expect(input).toHaveValue("Projet");
    expect(onValueChange).toHaveBeenLastCalledWith("project");
  });
});
