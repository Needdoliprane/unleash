// SPDX-License-Identifier: Apache-2.0
import { afterEach, expect, it, vi } from "vitest";
import {
  buildWorkflowMarkdown,
  downloadJsonFile,
  downloadMarkdownFile,
} from "../utils/markdownExport";

const workflow = {
  name: "Rapprochement de décembre",
  steps: [
    { id: "lire", label: "Lire les lignes", kind: "action" },
    { id: "trier", label: "Trier les dates", kind: "action" },
  ],
};
const links = () => Array.from(document.querySelectorAll("a[download]"));

function browser(click: (link: HTMLAnchorElement) => void) {
  const files: Blob[] = [];
  const revoke = vi.fn();
  vi.stubGlobal(
    "URL",
    class extends URL {
      static override createObjectURL(blob: Blob | MediaSource) {
        if (!(blob instanceof Blob)) throw new Error("Un fichier est attendu");
        files.push(blob);
        return "blob:parcel-" + String(files.length);
      }
      static override revokeObjectURL = revoke;
    },
  );
  vi.spyOn(HTMLAnchorElement.prototype, "click").mockImplementation(function (
    this: HTMLAnchorElement,
  ) {
    click(this);
  });
  vi.useFakeTimers();
  return { files, revoke };
}

afterEach(() => {
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  for (const link of links()) link.remove();
});

it("libère toutes les ressources des deux formats après des clics en échec", () => {
  const { files, revoke } = browser(() => {
    throw new Error("Téléchargement interrompu");
  });
  for (const save of [downloadJsonFile, downloadMarkdownFile, downloadJsonFile]) {
    expect(save("decembre", JSON.stringify(workflow))).toBe(false);
  }
  expect(files).toHaveLength(3);
  vi.advanceTimersByTime(1100);
  expect.soft(links().length, "liens restants après trois refus").toBe(0);
  expect(revoke.mock.calls).toEqual([["blob:parcel-1"], ["blob:parcel-2"], ["blob:parcel-3"]]);
});

it("tolère le retrait du lien pendant le clic et libère son URL", () => {
  const { revoke } = browser((link) => {
    link.remove();
  });
  expect.soft(downloadJsonFile("decembre.json", JSON.stringify(workflow))).toBe(true);
  expect(links()).toHaveLength(0);
  vi.advanceTimersByTime(1100);
  expect(revoke).toHaveBeenCalledExactlyOnceWith("blob:parcel-1");
});

it("produit deux fichiers distincts et ne révoque pas l’URL pendant le clic", async () => {
  const names: string[] = [];
  const { files, revoke } = browser((link) => {
    names.push(link.download);
  });
  const source = JSON.stringify(workflow);
  const markdown = buildWorkflowMarkdown({
    ...workflow,
    modelPolicy: "forbidden",
    sourceJson: source,
  });
  expect(downloadJsonFile("decembre", source)).toBe(true);
  expect(downloadMarkdownFile("decembre.md", markdown)).toBe(true);
  expect(names).toEqual(["decembre.json", "decembre.md"]);
  expect(links()).toHaveLength(0);
  expect(revoke).not.toHaveBeenCalled();
  vi.advanceTimersByTime(1100);
  expect(revoke.mock.calls).toEqual([["blob:parcel-1"], ["blob:parcel-2"]]);
  vi.useRealTimers();
  const text = (file: Blob) =>
    new Promise<string>((resolve, reject) => {
      const reader = new FileReader();
      reader.onload = () => {
        if (typeof reader.result === "string") resolve(reader.result);
        else reject(new Error("Le fichier doit contenir du texte"));
      };
      reader.onerror = () => {
        reject(new Error("Lecture impossible"));
      };
      reader.readAsText(file);
    });
  const contents = await Promise.all(files.map(text));
  expect(files.map((file) => file.type)).toEqual([
    "application/json;charset=utf-8",
    "text/markdown;charset=utf-8",
  ]);
  expect(contents).toEqual([source, markdown]);
  expect(markdown).toContain("1. **Lire les lignes** (action)\n2. **Trier les dates** (action)");
  expect(markdown).toContain(source);
});
