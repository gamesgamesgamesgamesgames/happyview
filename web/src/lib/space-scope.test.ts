import { describe, expect, it } from "vitest";

import { describeScope } from "./linked-repo-scopes";
import { validateSpaceRest } from "./space-scope";

describe("validateSpaceRest", () => {
  it("accepts what the server accepts", () => {
    for (const rest of [
      "org.atgrp.members?authority=*&action=read",
      "com.example.forum",
      "com.example.forum?action=read_self",
      "*?authority=*&collection=*",
      "com.example.forum?manage=create&manage=update",
      "?spaceType=com.example.forum",
      "com.example.forum?authority=did:plc:abc123&skey=main&collection=com.example.post",
    ]) {
      expect(validateSpaceRest(rest), rest).toBeNull();
    }
  });

  it("refuses what the server refuses, saying why", () => {
    expect(validateSpaceRest("")).toBe(
      "space scope requires a space type or *",
    );
    expect(validateSpaceRest("com.example.forum?bogus=1")).toBe(
      "unsupported space scope parameter: bogus",
    );
    expect(
      validateSpaceRest("com.example.forum?spaceType=com.example.other"),
    ).toBe("space scope names its space type twice");
    expect(validateSpaceRest("forum")).toBe("invalid space type: forum");
    expect(validateSpaceRest("com.example.forum?authority=someone")).toMatch(
      /invalid space authority/,
    );
    expect(
      validateSpaceRest("com.example.forum?authority=*&authority=self"),
    ).toBe("space scope authority may be given once");
    expect(validateSpaceRest("com.example.forum?skey=..")).toBe(
      "invalid space key: ..",
    );
    expect(validateSpaceRest("com.example.forum?action=write")).toBe(
      "invalid space action: write",
    );
    expect(validateSpaceRest("com.example.forum?manage=read")).toBe(
      "invalid space manage: read",
    );
    expect(validateSpaceRest("com.example.forum?action=read,create")).toBe(
      "space action values are repeated parameters, not a comma-separated list — write action=read&action=create",
    );
  });
});

describe("describeScope for spaces", () => {
  it("names the space type", () => {
    expect(describeScope("space:org.atgrp.members?action=read")).toMatchObject({
      heading: "Use spaces",
      target: "org.atgrp.members",
    });
    expect(describeScope("space:*")).toMatchObject({
      target: "every space type",
    });
  });
});
