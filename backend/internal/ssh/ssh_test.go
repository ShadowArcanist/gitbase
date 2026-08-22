package ssh

import (
	"io"
	"net"
	"sync"
	"testing"
	"time"

	gossh "golang.org/x/crypto/ssh"
)

func TestHandleConnClosesFailedHandshake(t *testing.T) {
	conn := &trackingConn{}
	server := &Server{}

	server.handleConn(conn, &gossh.ServerConfig{NoClientAuth: true})

	if !conn.wasClosed() {
		t.Fatal("connection was not closed")
	}
}

func TestHandleConnSetsHandshakeDeadline(t *testing.T) {
	conn := &trackingConn{}
	server := &Server{}

	server.handleConn(conn, &gossh.ServerConfig{NoClientAuth: true})

	if conn.lastDeadline().IsZero() {
		t.Fatal("handshake deadline was not set")
	}
}

type trackingConn struct {
	mu       sync.Mutex
	closed   bool
	deadline time.Time
}

func (c *trackingConn) Read([]byte) (int, error)    { return 0, io.EOF }
func (c *trackingConn) Write(p []byte) (int, error) { return len(p), nil }

func (c *trackingConn) Close() error {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.closed = true
	return nil
}

func (c *trackingConn) LocalAddr() net.Addr  { return testAddr("local") }
func (c *trackingConn) RemoteAddr() net.Addr { return testAddr("remote") }

func (c *trackingConn) SetDeadline(deadline time.Time) error {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.deadline = deadline
	return nil
}

func (c *trackingConn) SetReadDeadline(time.Time) error  { return nil }
func (c *trackingConn) SetWriteDeadline(time.Time) error { return nil }

func (c *trackingConn) wasClosed() bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.closed
}

func (c *trackingConn) lastDeadline() time.Time {
	c.mu.Lock()
	defer c.mu.Unlock()
	return c.deadline
}

type testAddr string

func (a testAddr) Network() string { return string(a) }
func (a testAddr) String() string  { return string(a) }
