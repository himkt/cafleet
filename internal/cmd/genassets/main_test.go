package main

import (
	"bytes"
	"errors"
	"go/ast"
	"go/format"
	"go/parser"
	"go/token"
	"os"
	"path/filepath"
	"slices"
	"strconv"
	"syscall"
	"testing"
)

const (
	testVersionMirrorPath        = "cmd/cafleet/version.go"
	testVersionMirrorHeader      = "package main\n\n"
	testVersionMirrorDeclaration = "const versionMajor, versionMinor, versionPatch"
)

func TestGenerate(t *testing.T) {
	inputs := []assetFixture{
		{"VERSION", "12.0.40\n"},
		{testVersionMirrorPath, testVersionMirrorHeader + testVersionMirrorDeclaration + " = 12, 0, 40\n"},
		{"assets/schema.sql", "-- café\r\nCREATE TABLE x (name TEXT);\n"},
		{"assets/skills/_branch/inner/_leaf.txt", "line\n\"quoted\"\\\t"},
		{"assets/skills/_branch.txt", "sort before slash"},
		{"assets/skills/Z.txt", ""},
		{"assets/skills/_branch/.hidden.txt", "skip nested dot file"},
		{"assets/skills/_branch/.private/nested.txt", "skip nested dot tree"},
		{"assets/skills/.hidden.txt", "skip root dot file"},
		{"assets/skills/.private/nested.txt", "skip root dot tree"},
		{"assets/presets/_default.txt", "\x00\xff\r\n"},
		{"assets/extensions/z.txt", "ASCII key"},
		{"assets/extensions/日本語.txt", "日本語\n"},
	}
	firstRoot := writeAssetFixture(t, inputs)
	slices.Reverse(inputs)
	secondRoot := writeAssetFixture(t, inputs)

	firstSource, err := generate(firstRoot)
	if err != nil {
		t.Fatalf("generate first root: %v", err)
	}
	secondSource, err := generate(secondRoot)
	if err != nil {
		t.Fatalf("generate second root: %v", err)
	}
	if !bytes.Equal(firstSource, secondSource) {
		t.Fatalf("generation depends on fixture location or creation order:\nfirst:\n%s\nsecond:\n%s", firstSource, secondSource)
	}
	formatted, err := format.Source(firstSource)
	if err != nil {
		t.Fatalf("format generated source: %v", err)
	}
	if !bytes.Equal(firstSource, formatted) {
		t.Fatal("generated source is not gofmt-formatted")
	}

	file, err := parser.ParseFile(token.NewFileSet(), "cafleet_generated.go", firstSource, 0)
	if err != nil {
		t.Fatalf("parse generated source: %v", err)
	}
	if file.Name.Name != "cafleet" {
		t.Errorf("generated package = %q, want cafleet", file.Name.Name)
	}
	values := make(map[string]ast.Expr)
	untypedConstants := make(map[string]ast.Expr)
	for _, decl := range file.Decls {
		group, ok := decl.(*ast.GenDecl)
		if !ok {
			continue
		}
		for _, spec := range group.Specs {
			value, ok := spec.(*ast.ValueSpec)
			if !ok || len(value.Names) != len(value.Values) {
				continue
			}
			for i, name := range value.Names {
				values[name.Name] = value.Values[i]
				if group.Tok == token.CONST && value.Type == nil {
					untypedConstants[name.Name] = value.Values[i]
				}
			}
		}
	}
	for _, want := range []assetFixture{
		{"VersionMajor", "12"},
		{"VersionMinor", "0"},
		{"VersionPatch", "40"},
	} {
		value := untypedConstants[want.path]
		literal, ok := value.(*ast.BasicLit)
		if !ok || literal.Kind != token.INT || literal.Value != want.content {
			t.Errorf("%s = %v, want untyped integer constant %s", want.path, value, want.content)
		}
	}
	for _, want := range []assetFixture{
		{"Version", "12.0.40"},
		{"SchemaSQL", "-- café\r\nCREATE TABLE x (name TEXT);\n"},
	} {
		if got := generatedString(t, values[want.path]); got != want.content {
			t.Errorf("%s = %q, want %q", want.path, got, want.content)
		}
	}
	for _, table := range []struct {
		name    string
		entries []assetFixture
	}{
		{"Skills", []assetFixture{
			{"Z.txt", ""},
			{"_branch.txt", "sort before slash"},
			{"_branch/inner/_leaf.txt", "line\n\"quoted\"\\\t"},
		}},
		{"Presets", []assetFixture{{"_default.txt", "\x00\xff\r\n"}}},
		{"Extensions", []assetFixture{{"z.txt", "ASCII key"}, {"日本語.txt", "日本語\n"}}},
	} {
		t.Run(table.name, func(t *testing.T) {
			literal, ok := values[table.name].(*ast.CompositeLit)
			if !ok {
				t.Fatalf("expected map literal, got %T", values[table.name])
			}
			mapType, ok := literal.Type.(*ast.MapType)
			if !ok || !isStringType(mapType.Key) || !isStringType(mapType.Value) {
				t.Fatalf("expected map[string]string, got %v", literal.Type)
			}
			got := make([]assetFixture, 0, len(literal.Elts))
			for _, elt := range literal.Elts {
				entry, ok := elt.(*ast.KeyValueExpr)
				if !ok {
					t.Fatalf("expected map entry, got %T", elt)
				}
				got = append(got, assetFixture{generatedString(t, entry.Key), generatedString(t, entry.Value)})
			}
			if !slices.Equal(got, table.entries) {
				t.Errorf("entries = %q, want %q", got, table.entries)
			}
		})
	}
}

func TestGenerateRejectsInvalidReleaseInput(t *testing.T) {
	for _, test := range []struct {
		name    string
		path    string
		content string
	}{
		{"version without newline", "VERSION", "1.2.3"},
		{"version with extra line", "VERSION", "1.2.3\n\n"},
		{"version with CRLF", "VERSION", "1.2.3\r\n"},
		{"version with leading zero", "VERSION", "01.2.3\n"},
		{"version with non-digit component", "VERSION", "1.x.3\n"},
		{"version with missing component", "VERSION", "1.2\n"},
		{"version with prerelease", "VERSION", "1.2.3-rc.1\n"},
		{"schema with only whitespace", "assets/schema.sql", " \t\r\n\u0085\u3000"},
		{"schema with invalid UTF-8", "assets/schema.sql", "CREATE TABLE x (id INT);\xff"},
	} {
		t.Run(test.name, func(t *testing.T) {
			root := writeAssetFixture(t, validAssetFixture())
			writeAssetFile(t, root, assetFixture{test.path, test.content})
			assertGenerationFails(t, root)
		})
	}
}

func TestGenerateRejectsMissingInputs(t *testing.T) {
	for _, path := range []string{"VERSION", testVersionMirrorPath, "assets/schema.sql", "assets/extensions"} {
		t.Run(path, func(t *testing.T) {
			root := writeAssetFixture(t, validAssetFixture())
			if err := os.RemoveAll(filepath.Join(root, path)); err != nil {
				t.Fatal(err)
			}
			assertGenerationFails(t, root)
		})
	}
}

func TestGenerateRejectsInvalidVersionMirror(t *testing.T) {
	for _, test := range []struct {
		name   string
		source string
	}{
		{"missing declaration", testVersionMirrorHeader},
		{"wrong package", "package cafleet\n" + testVersionMirrorDeclaration + " = 1, 2, 3\n"},
		{"wrong name order", testVersionMirrorHeader + "const versionMinor, versionMajor, versionPatch = 2, 1, 3\n"},
		{"typed constants", testVersionMirrorHeader + testVersionMirrorDeclaration + " int = 1, 2, 3\n"},
		{"non-decimal literal", testVersionMirrorHeader + testVersionMirrorDeclaration + " = 0x1, 2, 3\n"},
		{"computed value", testVersionMirrorHeader + testVersionMirrorDeclaration + " = 0+1, 2, 3\n"},
		{"extra value", testVersionMirrorHeader + testVersionMirrorDeclaration + " = 1, 2, 3, 4\n"},
		{"duplicate declaration", testVersionMirrorHeader + testVersionMirrorDeclaration + " = 1, 2, 3\n" + testVersionMirrorDeclaration + " = 1, 2, 3\n"},
		{"syntax error", testVersionMirrorHeader + testVersionMirrorDeclaration + " = 1, 2,\n"},
	} {
		t.Run(test.name, func(t *testing.T) {
			root := writeAssetFixture(t, validAssetFixture())
			writeAssetFile(t, root, assetFixture{testVersionMirrorPath, test.source})
			assertGenerationFails(t, root)
		})
	}
}

func TestWriteGeneratedPreservesOutputOnVersionMirrorMismatch(t *testing.T) {
	for _, test := range []struct {
		name   string
		values string
	}{
		{"major", "4, 2, 3"},
		{"minor", "1, 0, 3"},
		{"patch", "1, 2, 4"},
	} {
		t.Run(test.name, func(t *testing.T) {
			root := writeAssetFixture(t, validAssetFixture())
			path := filepath.Join(root, "cafleet_generated.go")
			if err := writeGenerated(root); err != nil {
				t.Fatalf("publish with matching versions: %v", err)
			}
			before, err := os.ReadFile(path)
			if err != nil {
				t.Fatal(err)
			}
			writeAssetFile(t, root, assetFixture{testVersionMirrorPath, testVersionMirrorHeader + testVersionMirrorDeclaration + " = " + test.values + "\n"})
			writeAssetFile(t, root, assetFixture{"assets/skills/entry.txt", "updated skill"})

			if err := writeGenerated(root); err == nil {
				t.Error("publication succeeded with a version mirror mismatch")
			}
			after, err := os.ReadFile(path)
			if err != nil {
				t.Fatal(err)
			}
			if !bytes.Equal(after, before) {
				t.Error("version mirror mismatch changed the published output")
			}
		})
	}
}

func TestGenerateRejectsEmptyAssetRoot(t *testing.T) {
	for _, tree := range []string{"skills", "presets", "extensions"} {
		t.Run(tree, func(t *testing.T) {
			root := writeAssetFixture(t, validAssetFixture())
			if err := os.Remove(filepath.Join(root, "assets", tree, "entry.txt")); err != nil {
				t.Fatal(err)
			}
			writeAssetFile(t, root, assetFixture{"assets/" + tree + "/.private/entry.txt", "hidden"})
			assertGenerationFails(t, root)
		})
	}
}

func TestGenerateRejectsInvalidUTF8AssetName(t *testing.T) {
	root := writeAssetFixture(t, validAssetFixture())
	dir := filepath.Join(root, "assets", "skills")
	name := ".invalid-\xff.txt"
	if err := os.WriteFile(filepath.Join(dir, name), []byte("invalid name"), 0o600); err != nil {
		if errors.Is(err, syscall.EILSEQ) {
			t.Skipf("filesystem rejects invalid UTF-8 filenames: %v", err)
		}
		t.Fatal(err)
	}
	entries, err := os.ReadDir(dir)
	if err != nil {
		t.Fatal(err)
	}
	if !slices.ContainsFunc(entries, func(entry os.DirEntry) bool { return entry.Name() == name }) {
		t.Skip("filesystem rewrites invalid UTF-8 filenames")
	}
	assertGenerationFails(t, root)
}

func TestGenerateRejectsUnreadableAsset(t *testing.T) {
	root := writeAssetFixture(t, validAssetFixture())
	path := filepath.Join(root, "assets", "skills", "entry.txt")
	if err := os.Chmod(path, 0); err != nil {
		t.Fatal(err)
	}
	if _, err := os.ReadFile(path); err == nil {
		t.Skip("process can read files with no permission bits")
	} else if !errors.Is(err, os.ErrPermission) {
		t.Fatalf("expected permission error reading fixture: %v", err)
	}
	assertGenerationFails(t, root)
}

type assetFixture struct {
	path    string
	content string
}

func validAssetFixture() []assetFixture {
	return []assetFixture{
		{"VERSION", "1.2.3\n"},
		{testVersionMirrorPath, testVersionMirrorHeader + testVersionMirrorDeclaration + " = 1, 2, 3\n"},
		{"assets/schema.sql", "CREATE TABLE x (id INT);\n"},
		{"assets/skills/entry.txt", "skill"},
		{"assets/presets/entry.txt", "preset"},
		{"assets/extensions/entry.txt", "extension"},
	}
}

func writeAssetFixture(t *testing.T, inputs []assetFixture) string {
	t.Helper()
	root := t.TempDir()
	for _, input := range inputs {
		writeAssetFile(t, root, input)
	}
	return root
}

func writeAssetFile(t *testing.T, root string, input assetFixture) {
	t.Helper()
	path := filepath.Join(root, filepath.FromSlash(input.path))
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(path, []byte(input.content), 0o600); err != nil {
		t.Fatal(err)
	}
}

func assertGenerationFails(t *testing.T, root string) {
	t.Helper()
	if _, err := generate(root); err == nil {
		t.Fatal("generation succeeded with invalid inputs")
	}
}

func generatedString(t *testing.T, expr ast.Expr) string {
	t.Helper()
	literal, ok := expr.(*ast.BasicLit)
	if !ok || literal.Kind != token.STRING {
		t.Fatalf("expected string literal, got %v", expr)
	}
	value, err := strconv.Unquote(literal.Value)
	if err != nil {
		t.Fatalf("decode string literal %s: %v", literal.Value, err)
	}
	return value
}

func isStringType(expr ast.Expr) bool {
	ident, ok := expr.(*ast.Ident)
	return ok && ident.Name == "string"
}
