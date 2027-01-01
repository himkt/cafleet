package runner

import (
	"errors"
	"io"
	"syscall"
	"time"
)

type PreviewReadiness string

type ProgrammaticWrite struct {
	State string
	Bytes int
}

type NativeWriter struct {
	transport     *Transport
	readyProof    *DrainedInput
	readyDeadline time.Time
}

type NativeWriteGuard interface {
	BeginWrite(transport *Transport, offered []byte, completionDeadline time.Time) (time.Time, error)
	MarkIOPossible()
	RecordWriteResult(written int, writeErr error, offered int) error
	WritesComposerLiteral() bool
	Deferred() bool
}

func NewNativeWriter(transport *Transport) *NativeWriter {
	return &NativeWriter{transport: transport}
}

func (w *NativeWriter) ValidatePermission(proof *DrainedInput, deadline time.Time) error {
	if err := w.transport.ValidateInputProof(proof, deadline); err != nil {
		return err
	}
	if proof.PointerGeneration != w.transport.PointerGeneration() {
		return errors.New("input drain pointer binding changed")
	}
	return nil
}

func (w *NativeWriter) ValidateComposer(proof *DrainedInput, deadline time.Time) error {
	if err := w.transport.ValidateInputProof(proof, deadline); err != nil {
		return err
	}
	if !w.transport.PreviewScreenCurrent() || proof.health.Eligibility != "composer_empty" || proof.health.Visibility != "not_visible" {
		return errors.New("input drain is not eligible for composer input")
	}
	return nil
}

func (w *NativeWriter) PreviewReady(proof *DrainedInput, outer, native io.Reader, deadline time.Time) (PreviewReadiness, error) {
	w.readyProof = nil
	if err := w.ValidatePermission(proof, deadline); err != nil {
		return "", err
	}
	if !w.transport.PreviewScreenCurrent() {
		w.transport.InvalidateInputDrain()
		return "changed", nil
	}

	status, err := w.transport.PollPreviewOuter(outer, deadline)
	if err == nil && status == "quiet" {
		status, err = w.transport.PollPreviewChild(native, deadline)
	}
	if err != nil {
		if proof.turn == w.transport.turn {
			w.transport.InvalidateInputDrain()
		}
		return "", err
	}
	if status != "quiet" {
		return PreviewReadiness(status), nil
	}
	w.readyProof, w.readyDeadline = proof, deadline
	return "ready", nil
}

func (w *NativeWriter) WritePreview(proof *DrainedInput, native io.Writer, offered []byte, deadline time.Time) (ProgrammaticWrite, error) {
	if err := w.ValidatePermission(proof, deadline); err != nil {
		return ProgrammaticWrite{}, err
	}
	if w.readyProof != proof || len(offered) == 0 {
		return ProgrammaticWrite{}, errors.New("preview requires a fresh readiness check and nonempty bytes")
	}
	if !w.readyDeadline.IsZero() && (deadline.IsZero() || w.readyDeadline.Before(deadline)) {
		deadline = w.readyDeadline
	}
	if err := w.transport.ConsumeInputProof(proof, deadline); err != nil {
		return ProgrammaticWrite{}, err
	}
	w.readyProof = nil
	written, err := native.Write(offered)
	if written == 0 && err == nil {
		return ProgrammaticWrite{State: "pending"}, nil
	}
	return nativeWriteResult(written, err, len(offered))
}

func (w *NativeWriter) WriteProgrammatic(native io.Writer, offered []byte, guard NativeWriteGuard, completionDeadline time.Time) (ProgrammaticWrite, error) {
	writeDeadline, err := guard.BeginWrite(w.transport, offered, completionDeadline)
	if err != nil {
		return ProgrammaticWrite{}, err
	}
	w.readyProof = nil
	w.transport.InvalidateInputDrain()
	if err := w.transport.checkDeadline(writeDeadline); err != nil {
		return ProgrammaticWrite{}, err
	}

	w.transport.cancelLookup()
	guard.MarkIOPossible()
	written, writeErr := native.Write(offered)
	if guard.WritesComposerLiteral() && (written > 0 || writeErr != nil && !retryableNativeWrite(writeErr)) {
		w.transport.markComposerLiteralWrite()
	}
	recordErr := guard.RecordWriteResult(written, writeErr, len(offered))
	result, err := nativeWriteResult(written, writeErr, len(offered))
	if recordErr != nil {
		if writeErr != nil {
			return result, errors.Join(writeErr, recordErr)
		}
		return result, recordErr
	}
	if !guard.Deferred() {
		if deadlineErr := w.transport.checkDeadline(completionDeadline); deadlineErr != nil {
			return result, deadlineErr
		}
	}
	return result, err
}

func retryableNativeWrite(err error) bool {
	return errors.Is(err, syscall.EAGAIN) || errors.Is(err, syscall.EWOULDBLOCK) || errors.Is(err, syscall.EINTR)
}

func nativeWriteResult(written int, writeErr error, offered int) (ProgrammaticWrite, error) {
	if written < 0 || written > offered {
		return ProgrammaticWrite{}, errors.New("native input writer returned an invalid byte count")
	}
	if written == 0 {
		switch {
		case retryableNativeWrite(writeErr):
			return ProgrammaticWrite{State: "pending"}, nil
		case writeErr != nil:
			return ProgrammaticWrite{}, writeErr
		case offered != 0:
			return ProgrammaticWrite{}, errors.New("native input write returned zero bytes")
		}
	}
	if written == offered {
		return ProgrammaticWrite{State: "complete", Bytes: written}, writeErr
	}
	return ProgrammaticWrite{State: "partial", Bytes: written}, writeErr
}
