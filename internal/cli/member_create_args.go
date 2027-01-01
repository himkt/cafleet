package cli

import (
	"strings"
	"unicode/utf8"

	"github.com/himkt/cafleet/internal/backend"
	"github.com/himkt/cafleet/internal/install"
	"github.com/himkt/cafleet/internal/panelock"
	"github.com/ncruces/go-sqlite3"
)

const (
	memberCreatePath  = "cafleet member create"
	memberCreateFleet = "--fleet-id <INT>"
	memberCreateName  = "--name <NAME>"
	memberCreateBody  = "<PROMPT|--file <PATH>>"
	memberCreateUsage = memberCreatePath + " [OPTIONS] " + memberCreateFleet + " " + memberCreateName + " " + memberCreateBody
)

func memberCreateCommand() commandSpec {
	return commandSpec{
		usage:   memberCreateUsage,
		options: []string{"--fleet-id", "--name", "--description", "--coding-agent", "--model", "--effort", "--permission-mode", "--file", "--json"},
		help: `Register a member and spawn its coding-agent pane

Usage: ` + memberCreateUsage + `

Arguments:
  [PROMPT]  Literal inline spawn prompt. Exactly one of PROMPT / --file

Options:
      --database-url <URL>           ` + databaseHelp + `
      --fleet-id <INT>               The fleet the new member joins
      --name <NAME>                  Display name
      --description <DESCRIPTION>    Describe the member’s purpose [default: ""]
      --coding-agent <CODING_AGENT>  Backend binary to spawn / record [default: inherits the Director's backend] [possible values: ` + strings.Join(install.Agents(), ", ") + `]
      --model <MODEL>                Model passed to the backend binary
      --effort <EFFORT>              Reasoning-effort level, validated against the resolved backend's levels
      --permission-mode <MODE>       Launch-only native permission policy for the resolved backend — claude: default, manual, dontAsk, acceptEdits, auto, bypassPermissions, plan (default auto); codex: on-request, never, approve-for-me (default approve-for-me); opencode: cafleet, cafleet-ask (default cafleet-ask)
      --file <PATH>                  UTF-8 file whose contents are the spawn prompt (` + "`-`" + ` = stdin)
      --json                         Output in JSON format
  -h, --help                         Print help
`,
		run: runMemberCreate, validate: validateArguments(parseMemberCreate),
	}
}

func runMemberCreate(ctx commandContext, args []string) error {
	input, err := parseMemberCreate(&ctx, args)
	if err != nil {
		return err
	}
	return withBrokerDatabase(ctx, func(conn *sqlite3.Conn) error {
		return createMemberWithInput(conn, input, panelock.LayoutLockWait, ctx.explicitDatabaseURL, ctx.stdin,
			ctx.stdout, ctx.stderr, nativeMemberCreateHost())
	})
}

func parseMemberCreate(ctx *commandContext, args []string) (memberCreateArgs, error) {
	var result memberCreateArgs
	labels := map[string]string{
		"--fleet-id": memberCreateFleet, "--name": memberCreateName, "--description": "--description <DESCRIPTION>",
		"--coding-agent": "--coding-agent <CODING_AGENT>", "--model": "--model <MODEL>", "--effort": "--effort <EFFORT>",
		"--permission-mode": "--permission-mode <MODE>", "--file": "--file <PATH>",
	}
	optional := map[string]**string{
		"--coding-agent": &result.CodingAgent, "--model": &result.Model, "--effort": &result.Effort,
		"--permission-mode": &result.PermissionMode, "--file": &result.File,
	}
	seen := make(map[string]bool)
	var present []string
	options := true
	for len(args) != 0 {
		word := args[0]
		if options {
			if word == "--" {
				options, args = false, args[1:]
				continue
			}
			rest, handled, err := ctx.consumeCommon(args)
			if err != nil {
				return result, err
			}
			if handled {
				present = append(present, brokerDatabaseOption)
				args = rest
				continue
			}
		}
		args = args[1:]
		if !options || word == "-" || !strings.HasPrefix(word, "-") {
			if result.Prompt != nil {
				return result, usageError(memberCreateUsage, "unexpected argument '%s' found", word)
			}
			if !utf8.ValidString(word) {
				return result, usageError("", "invalid UTF-8 was detected in one or more arguments")
			}
			result.Prompt = &word
			continue
		}
		key, value, assigned := strings.Cut(word, "=")
		if key == "--json" {
			if assigned {
				return result, usageError(memberCreateUsage, "unexpected value '%s' for '--json' found; no more were expected", value)
			}
			if result.JSON {
				return result, usageError(memberCreateUsage, "the argument '--json' cannot be used multiple times")
			}
			result.JSON = true
			present = append(present, key)
			continue
		}
		label, known := labels[key]
		if !known {
			return result, unexpectedOption(memberCreateUsage, word)
		}
		var choices string
		if key == "--coding-agent" {
			choices = strings.Join(install.Agents(), ", ")
		}
		if !assigned {
			if len(args) == 0 || !optionValue(args[0]) {
				return result, ctx.missingOptionValue(args, label, choices)
			}
			value, args = args[0], args[1:]
		}
		if seen[key] {
			return result, usageError(memberCreateUsage, "the argument '%s' cannot be used multiple times", label)
		}
		seen[key] = true
		if !utf8.ValidString(value) {
			return result, usageError("", "invalid UTF-8 was detected in one or more arguments")
		}
		switch key {
		case "--fleet-id":
			id, err := parseBrokerID(value, "<INT>")
			if err != nil {
				return result, err
			}
			result.FleetID = id
		case "--name":
			result.Name = value
		case "--description":
			result.Description = value
		default:
			if key == "--coding-agent" {
				if _, ok := backend.Lookup(value); !ok {
					return result, invalidOptionValue(label, value, choices)
				}
			}
			*optional[key] = &value
		}
		if key != "--fleet-id" && key != "--name" && key != "--file" {
			present = append(present, label)
		}
	}
	usage := memberCreatePath + " " + memberCreateFleet + " " + memberCreateName
	for _, option := range present {
		usage += " " + option
	}
	usage += " " + memberCreateBody
	if result.Prompt != nil && result.File != nil {
		return result, usageError(usage, "the argument '--file <PATH>' cannot be used with '[PROMPT]'")
	}
	var missing []string
	if !seen["--fleet-id"] {
		missing = append(missing, memberCreateFleet)
	}
	if !seen["--name"] {
		missing = append(missing, memberCreateName)
	}
	if result.Prompt == nil && result.File == nil {
		missing = append(missing, memberCreateBody)
	}
	if len(missing) != 0 {
		return result, usageError(usage, "the following required arguments were not provided: %s", strings.Join(missing, ", "))
	}
	return result, nil
}
