package host

import "os"

func readExecutable(pid int) (string, os.FileInfo, error) {
	link := processDirectory(pid) + "/exe"
	path, err := os.Readlink(link)
	if err != nil {
		return "", nil, err
	}
	file, err := os.Stat(link)
	if err != nil {
		return "", nil, err
	}
	return path, file, nil
}
