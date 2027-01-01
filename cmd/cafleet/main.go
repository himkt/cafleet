package main

import (
	"os"
	"os/signal"
	"syscall"

	"github.com/himkt/cafleet/internal/cli"
)

func main() {
	// A caught signal is reset across exec, preserving a native child's SIGPIPE default.
	signal.Notify(make(chan os.Signal, 1), syscall.SIGPIPE)
	os.Exit(cli.Run(os.Args[1:], os.Stdout, os.Stderr))
}
