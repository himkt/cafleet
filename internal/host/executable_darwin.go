package host

import (
	"bytes"
	"fmt"
	"os"
	"unsafe"
)

func readExecutable(pid int) (string, os.FileInfo, error) {
	const procPIDPathInfo = 11
	var buffer [4096]byte
	if _, err := procPIDInfo(pid, procPIDPathInfo, unsafe.Pointer(&buffer[0]), uintptr(len(buffer))); err != nil {
		return "", nil, err
	}
	end := bytes.IndexByte(buffer[:], 0)
	if end <= 0 || buffer[0] != '/' {
		return "", nil, fmt.Errorf("invalid executable path for process %d", pid)
	}
	path := string(buffer[:end])
	file, err := os.Stat(path)
	if err != nil {
		return "", nil, err
	}
	return path, file, nil
}
