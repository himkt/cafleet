import { execFileSync } from "node:child_process";

function cargo(command, ...args) {
  return execFileSync("cargo", [command, "--locked", ...args], {
    cwd: process.argv[2] ?? process.cwd(),
    encoding: "utf8",
    stdio: ["ignore", "pipe", "inherit"],
  });
}

const metadata = JSON.parse(cargo("metadata", "--format-version", "1", "--no-deps"));
const terminal = metadata.packages.find(({ name }) => name === "cafleet-terminal");
if (metadata.workspace_members.length !== 1 || metadata.workspace_members[0] !== terminal?.id) {
  throw new Error("The root Cargo workspace must contain only cafleet-terminal");
}
if (!Array.isArray(terminal.features.pty)) {
  throw new Error("cafleet-terminal must expose the Unix pty feature");
}

const ptyPackages = new Set(["filedescriptor", "nix", "portable-pty", "rustix"]);
for (const dependency of terminal.dependencies) {
  if (terminal.features.pty.includes(`dep:${dependency.rename ?? dependency.name}`)) {
    ptyPackages.add(dependency.name);
  }
}

const portableGraph = cargo(
  "tree", "-p", "cafleet-terminal", "--edges", "normal,build",
  "--prefix", "none", "--format", "{p}",
);
const packageNames = new Set(portableGraph.trim().split("\n").map(line => line.split(/\s/)[0]));
for (const name of packageNames) {
  if (ptyPackages.has(name)) {
    console.error(`The portable cafleet-terminal dependency graph contains ${name}`);
    process.exitCode = 1;
  }
}
