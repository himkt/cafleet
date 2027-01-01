package terminal

import "golang.org/x/sys/unix"

const (
	attachedGetAttributes = unix.TIOCGETA
	attachedSetAttributes = unix.TIOCSETA
)

func makeAttachedRaw(attrs *unix.Termios) {
	attrs.Iflag &^= unix.IMAXBEL | unix.IXOFF | unix.INPCK | unix.BRKINT | unix.PARMRK |
		unix.ISTRIP | unix.INLCR | unix.IGNCR | unix.ICRNL | unix.IXON | unix.IGNPAR
	attrs.Iflag |= unix.IGNBRK
	attrs.Oflag &^= unix.OPOST
	attrs.Lflag &^= unix.ECHO | unix.ECHOE | unix.ECHOK | unix.ECHONL | unix.ICANON |
		unix.ISIG | unix.IEXTEN | unix.NOFLSH | unix.TOSTOP | unix.PENDIN
	attrs.Cflag = attrs.Cflag&^(unix.CSIZE|unix.PARENB) | unix.CS8 | unix.CREAD
	attrs.Cc[unix.VMIN], attrs.Cc[unix.VTIME] = 1, 0
}
