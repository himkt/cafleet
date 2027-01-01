package host

import "golang.org/x/sys/unix"

func blockTermination() (unix.Sigset_t, error) {
	var previous, blocked unix.Sigset_t
	blocked.Val[0] = deferredTerminationMask
	err := unix.PthreadSigmask(unix.SIG_BLOCK, &blocked, &previous)
	return previous, err
}

func restoreSignalMask(previous *unix.Sigset_t) error {
	return unix.PthreadSigmask(unix.SIG_SETMASK, previous, nil)
}
