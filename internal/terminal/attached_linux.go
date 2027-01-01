package terminal

import "golang.org/x/sys/unix"

const (
	attachedGetAttributes = unix.TCGETS
	attachedSetAttributes = unix.TCSETS
)

func makeAttachedRaw(attrs *unix.Termios) {
	attrs.Iflag &^= unix.IGNBRK | unix.BRKINT | unix.PARMRK | unix.ISTRIP |
		unix.INLCR | unix.IGNCR | unix.ICRNL | unix.IXON
	attrs.Oflag &^= unix.OPOST
	attrs.Lflag &^= unix.ECHO | unix.ECHONL | unix.ICANON | unix.ISIG | unix.IEXTEN
	attrs.Cflag = attrs.Cflag&^(unix.CSIZE|unix.PARENB) | unix.CS8
	attrs.Cc[unix.VMIN], attrs.Cc[unix.VTIME] = 1, 0
}
