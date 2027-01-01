package cli

import (
	"fmt"
	"io"

	"github.com/himkt/cafleet"
)

func Run(args []string, stdout, stderr io.Writer) int {
	if len(args) != 1 || args[0] != "--version" {
		fmt.Fprintln(stderr, "cafleet: this Go candidate accepts only --version")
		return 2
	}
	if _, err := fmt.Fprintln(stdout, "cafleet", cafleet.Version); err != nil {
		fmt.Fprintf(stderr, "cafleet: write version: %v\n", err)
		return 1
	}
	return 0
}
