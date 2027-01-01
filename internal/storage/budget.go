package storage

import (
	"context"
	"time"

	"github.com/ncruces/go-sqlite3"
)

// WithBudget inherits the existing interrupt context and scopes the deadline to work.
func WithBudget(conn *sqlite3.Conn, deadline time.Time, work func() error) error {
	parent := conn.GetInterrupt()
	ctx, cancel := context.WithDeadline(parent, deadline)
	defer cancel()
	if err := ctx.Err(); err != nil {
		return err
	}

	// The pinned driver checks the interrupt context for both busy timeouts and custom
	// handlers. Keeping the original handler installed also preserves its retry policy.
	conn.SetInterrupt(ctx)
	defer conn.SetInterrupt(parent)
	return work()
}
