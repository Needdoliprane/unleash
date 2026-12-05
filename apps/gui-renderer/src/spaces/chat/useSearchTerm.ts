// SPDX-License-Identifier: Apache-2.0

import { useEffect, useState } from "react";

export function useSearchTerm(input: string) {
  const [term, setTerm] = useState("");
  useEffect(() => {
    const timeout = window.setTimeout(() => {
      setTerm(input.trim());
    }, 180);
    return () => {
      window.clearTimeout(timeout);
    };
  }, [input]);
  return term;
}
