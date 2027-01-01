package mux

import (
	"errors"
	"fmt"
	"io/fs"
	"path/filepath"
	"strings"
)

func (walk CallerAncestry) RequireComplete() error {
	if walk.err != nil {
		cause := walk.err.Error()
		if errors.Is(walk.err, fs.ErrPermission) || strings.Contains(cause, "Operation not permitted") || strings.Contains(cause, "Permission denied") {
			return fmt.Errorf("cannot identify Director launch: %w. If sandboxed, retry the standalone command with host approval in the same Director session.", walk.err)
		}
		return fmt.Errorf("cannot identify Director launch: %w", walk.err)
	}
	if walk.stoppedPID != 0 {
		return fmt.Errorf("cannot identify Director launch: ancestry stopped at pid %d", walk.stoppedPID)
	}
	return nil
}

func (walk CallerAncestry) launchWrapperIndex(isWrapper func(pid int, argv []string) (bool, error)) (int, error) {
	if err := walk.RequireComplete(); err != nil {
		return 0, err
	}
	var found int
	for index := 1; index < len(walk.entries); index++ {
		entry := walk.entries[index]
		matches, err := isWrapper(entry.pid, entry.argv)
		if err != nil {
			return 0, err
		}
		if matches {
			if found != 0 {
				return 0, errors.New("multiple cafleet launch ancestors")
			}
			found = index
		}
	}
	return found, nil
}

func (walk CallerAncestry) ValidateLaunch(isWrapper func(pid int, argv []string) (bool, error)) error {
	index, err := walk.launchWrapperIndex(isWrapper)
	if err != nil {
		return err
	}
	if index != 0 {
		return errors.New("nested cafleet launch sessions are unsupported")
	}
	return nil
}

func (walk CallerAncestry) RequireLaunchWrapper(isWrapper func(pid int, argv []string) (bool, error)) (index int, pid int, err error) {
	index, err = walk.launchWrapperIndex(isWrapper)
	if err != nil {
		return 0, 0, err
	}
	if index == 0 {
		return 0, 0, errors.New("cafleet fleet create requires a verified cafleet launch session. Start the Director with cafleet launch and retry from inside it.")
	}
	return index, walk.entries[index].pid, nil
}

func (walk CallerAncestry) RequireNativeChild(wrapperIndex, nativePID int) error {
	if wrapperIndex <= 0 || wrapperIndex >= len(walk.entries) || walk.entries[wrapperIndex-1].pid != nativePID {
		return errors.New("caller is not descended from the native Director")
	}
	return nil
}

func (walk CallerAncestry) OuterFrom(wrapperIndex int) CallerAncestry {
	walk.entries = walk.entries[wrapperIndex:]
	return walk
}

func LaunchWrapperCandidate(sameExecutable bool, executable string, argv []string, isLaunchArgv func([]string) (bool, error)) (bool, error) {
	if !sameExecutable && !hasCafleetBasename(executable) && (len(argv) == 0 || !hasCafleetBasename(argv[0])) {
		return false, nil
	}
	launch, err := isLaunchArgv(argv)
	if err != nil {
		return false, err
	}
	if launch && !sameExecutable {
		return false, errors.New("ancestor cafleet launch uses another executable; select the launching binary")
	}
	return launch, nil
}

func hasCafleetBasename(path string) bool {
	// Rust file_name skips trailing dot components and preserves parent components.
	path = strings.TrimRight(path, "/")
	for strings.HasSuffix(path, "/.") {
		path = strings.TrimRight(strings.TrimSuffix(path, "/."), "/")
	}
	return filepath.Base(path) == "cafleet"
}
