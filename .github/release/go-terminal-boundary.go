package main

import (
	"fmt"
	"go/ast"
	"go/parser"
	"go/token"
	"io/fs"
	"os"
	"path"
	"path/filepath"
	"strconv"
	"strings"
)

func main() {
	root := "."
	if len(os.Args) == 2 {
		root = os.Args[1]
	} else if len(os.Args) != 1 {
		fmt.Fprintln(os.Stderr, "usage: go-terminal-boundary [repository-root]")
		os.Exit(2)
	}
	files := token.NewFileSet()
	failed := false
	report := func(pos token.Pos, message string) {
		fmt.Fprintf(os.Stderr, "%s: %s\n", files.Position(pos), message)
		failed = true
	}
	err := fs.WalkDir(os.DirFS(root), ".", func(name string, entry fs.DirEntry, err error) error {
		if err != nil {
			return err
		}
		if entry.IsDir() {
			switch {
			case name == "internal/terminal":
				return fs.SkipDir
			case name == ".", name == "cmd", name == "internal",
				strings.HasPrefix(name, "cmd/"), strings.HasPrefix(name, "internal/"):
				return nil
			default:
				return fs.SkipDir
			}
		}
		if !strings.HasSuffix(name, ".go") || strings.HasSuffix(name, "_test.go") {
			return nil
		}
		file, err := parser.ParseFile(files, filepath.Join(root, filepath.FromSlash(name)), nil, 0)
		if err != nil {
			return err
		}
		checkFile(file, report)
		return nil
	})
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
	if failed {
		os.Exit(1)
	}
}

func checkFile(file *ast.File, report func(token.Pos, string)) {
	systemImports := make(map[string]string)
	for _, spec := range file.Imports {
		name, err := strconv.Unquote(spec.Path.Value)
		if err != nil {
			report(spec.Pos(), err.Error())
			continue
		}
		switch name {
		case "github.com/creack/pty", "golang.org/x/term":
			report(spec.Pos(), name+" belongs in internal/terminal")
		case "golang.org/x/sys/unix", "syscall":
			alias := path.Base(name)
			if spec.Name != nil {
				alias = spec.Name.Name
			}
			if alias == "." {
				report(spec.Pos(), "use a named import for "+name+" so terminal APIs can be checked")
			} else {
				systemImports[alias] = name
			}
		}
	}
	ast.Inspect(file, func(node ast.Node) bool {
		selector, ok := node.(*ast.SelectorExpr)
		if !ok {
			return true
		}
		pkg, ok := selector.X.(*ast.Ident)
		if !ok || pkg.Obj != nil {
			return true
		}
		if name := systemImports[pkg.Name]; name != "" && terminalAPI(selector.Sel.Name) {
			report(selector.Pos(), name+"."+selector.Sel.Name+" belongs in internal/terminal")
		}
		return true
	})
}

func terminalAPI(name string) bool {
	switch name {
	case "Termios", "Winsize",
		"IoctlGetTermios", "IoctlSetTermios", "IoctlGetWinsize", "IoctlSetWinsize",
		"IoctlGetTermio", "IoctlSetTermio", "IoctlPtmget",
		"TCGETS", "TCSETS", "TCSETSW", "TCSETSF", "TCGETA", "TCSETA", "TCSETAW", "TCSETAF",
		"TCGETS2", "TCSETS2", "TCSETSW2", "TCSETSF2", "TCSBRK", "TCXONC", "TCFLSH":
		return true
	default:
		return strings.HasPrefix(name, "TIOC")
	}
}
