// SPDX-License-Identifier: Apache-2.0
// T-F014-007. Les données littérales d’une tâche restent distinctes des liaisons d’action.
import { useState } from "react";
import { fireEvent, render, screen } from "@testing-library/react";
import { expect, it } from "vitest";
import { WorkflowInputFields } from "../components/workflows/WorkflowNodeFields";

function editor(action: boolean, initial: Record<string, unknown>) {
  let latest = initial;
  function Box() {
    const [values, setValues] = useState(initial);
    return (
      <WorkflowInputFields
        value={values}
        action={action}
        suggestions={[]}
        onChange={(next) => {
          latest = next;
          setValues(next);
        }}
      />
    );
  }
  render(<Box />);
  const input = (key: string, value: string) => {
    fireEvent.change(screen.getByLabelText(key), { target: { value } });
  };
  return { input, values: () => latest };
}
it.each([true, false])("utilise des valeurs scalaires typées pour action=%s", (action) => {
  const wrap = (value: unknown) => (action ? { source: "literal", value } : value);
  const { input, values } = editor(action, { montant: wrap("12"), autre: wrap("texte") });
  for (const [kind, value] of [
    ["number", 0],
    ["boolean", true],
    ["null", null],
    ["string", ""],
  ] as const) {
    input("Type de valeur de montant", kind);
    expect(values().montant, "type et valeur de " + kind).toStrictEqual(wrap(value));
    expect(values().autre).toStrictEqual(wrap("texte"));
    if (value === null) expect(screen.getByLabelText("Valeur de montant")).toBeDisabled();
  }
  input("Valeur de montant", "0012");
  expect(values().montant).toStrictEqual(wrap("0012"));
});
it.each([true, false])(
  "empêche un nom vide ou déjà pris et retire seulement la ligne demandée, action=%s",
  (action) => {
    const { input, values } = editor(action, {
      ligne: action ? { source: "literal", value: 0 } : 0,
    });
    const add = screen.getByRole("button", { name: "Ajouter l’entrée" });
    const name = "Nom de la nouvelle entrée";
    input(name, "    ");
    expect(add).toBeDisabled();
    input(name, " ligne ");
    expect(add).toBeDisabled();
    input(name, " page ");
    expect(add).toBeEnabled();
    fireEvent.click(add);
    expect(screen.getByLabelText(name)).toHaveValue("");
    fireEvent.click(screen.getByRole("button", { name: "Supprimer l’entrée ligne" }));
    expect(values()).toEqual({ page: action ? { source: "literal", value: "" } : "" });
    fireEvent.click(screen.getByRole("button", { name: "Supprimer l’entrée page" }));
    expect(values()).toEqual({});
    expect(screen.getByText("Aucune entrée définie.")).toBeVisible();
  },
);
it("ne convertit pas un objet métier de tâche en liaison dynamique", () => {
  const archive = { source: "path", path: "/input/livre" };
  const { input, values } = editor(false, { archive, page: "5" });
  expect(screen.getByText("Valeur de archive · donnée structurée conservée")).toBeInTheDocument();
  expect(screen.queryByLabelText("Source de archive")).toBeNull();
  input("Valeur de page", "6");
  expect(values()).toEqual({ archive, page: "6" });
});
it("une transition de chemin à valeur retire la propriété path puis reçoit un entier", () => {
  const { input, values } = editor(true, { page: { source: "path", path: "/input/nombre" } });
  input("Source de page", "literal");
  expect(values()).toEqual({ page: { source: "literal", value: "" } });
  input("Type de valeur de page", "number");
  input("Valeur de page", "");
  expect(values()).toEqual({ page: { source: "literal", value: 0 } });
  input("Valeur de page", "-");
  expect(values()).toEqual({ page: { source: "literal", value: 0 } });
  input("Valeur de page", "-12");
  expect(values()).toEqual({ page: { source: "literal", value: -12 } });
});

it("initialise sans valeur un brouillon incomplet et laisse définir son premier littéral", () => {
  const { unmount } = render(
    <WorkflowInputFields value={undefined} action suggestions={[]} onChange={() => {}} />,
  );
  expect(screen.getByText("Aucune entrée définie.")).toBeVisible();
  unmount();
  const { input, values } = editor(true, { page: null });
  expect(screen.getByLabelText("Type de valeur de page")).toHaveValue("string");
  input("Valeur de page", "titre");
  expect(values()).toEqual({ page: { source: "literal", value: "titre" } });
});
