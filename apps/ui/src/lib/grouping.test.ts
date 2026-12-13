import { describe, expect, it } from "vitest";

import { projectAbbreviation, projectName } from "./grouping";

describe("projectAbbreviation", () => {
  it("takes two letters from a one-word project", () => {
    expect(projectAbbreviation("rein")).toBe("RE");
    expect(projectAbbreviation("api")).toBe("AP");
    expect(projectAbbreviation("desktop")).toBe("DE");
  });

  it("takes one letter from each word, so related names read apart", () => {
    expect(projectAbbreviation("rein-connect")).toBe("RC");
    expect(projectAbbreviation("my app")).toBe("MA");
  });

  it("reads letters of any script", () => {
    expect(projectAbbreviation("Über")).toBe("ÜB");
    expect(projectAbbreviation("Проект")).toBe("ПР");
    expect(projectAbbreviation("東京")).toBe("東京");
  });

  it("never gives more than two characters", () => {
    for (const name of ["rein", "rein-connect", "a-b-c", "workspace", "-", "ßtraße", "😀app"]) {
      expect([...projectAbbreviation(name)].length).toBeLessThanOrEqual(2);
    }
  });
});

describe("projectName", () => {
  it("takes the last folder of a Unix or a Windows path", () => {
    expect(projectName("/work/rein")).toBe("rein");
    expect(projectName("C:\\Users\\Me\\code\\notes")).toBe("notes");
  });
});
