package runner

import (
	"fmt"
	"io"
	"sync"

	"github.com/himkt/cafleet/internal/broker"
)

type diagnosticEcho struct {
	mu       sync.Mutex
	queue    chan string
	terminal bool
}

func (events *serviceEvents) startDiagnosticEcho(stderr io.Writer, terminal bool) (stop func(), done <-chan struct{}) {
	events.echo.stop()
	queue := make(chan string, serviceDiagnosticCapacity)
	finished := make(chan struct{})
	echo := &diagnosticEcho{queue: queue, terminal: terminal}
	events.echo = echo
	go func() {
		defer close(finished)
		for message := range queue {
			_, _ = fmt.Fprintln(stderr, "member runtime: "+message)
		}
	}()
	return echo.stop, finished
}

func (echo *diagnosticEcho) offer(source broker.RunnerDiagnosticSource, message string) {
	if echo == nil || echo.terminal && source == "preview_sweep" {
		return
	}
	echo.mu.Lock()
	defer echo.mu.Unlock()
	select {
	case echo.queue <- message:
	default:
	}
}

func (echo *diagnosticEcho) stop() {
	if echo == nil {
		return
	}
	echo.mu.Lock()
	defer echo.mu.Unlock()
	if echo.queue != nil {
		close(echo.queue)
		echo.queue = nil
	}
}
