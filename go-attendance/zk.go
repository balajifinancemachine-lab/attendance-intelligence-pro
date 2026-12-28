package main

import (
	"database/sql"
	"encoding/binary"
	"fmt"
	"io"
	"net"
	"strconv"
	"time"
)

func makeCommKey(key uint32, sessionID uint16, ticks byte) [4]byte {
	var k uint32
	for i := uint(0); i < 32; i++ {
		if (key & (1 << i)) != 0 {
			k = (k << 1) | 1
		} else {
			k <<= 1
		}
	}
	k += uint32(sessionID)
	var b [4]byte
	binary.LittleEndian.PutUint32(b[:], k)
	b[0] ^= 'Z'
	b[1] ^= 'K'
	b[2] ^= 'S'
	b[3] ^= 'O'
	return [4]byte{b[2] ^ ticks, b[3] ^ ticks, ticks, b[1] ^ ticks}
}

func createZKPacket(cmd, sessionID, replyID uint16, data []byte) []byte {
	buf := make([]byte, 8+len(data))
	binary.LittleEndian.PutUint16(buf[0:2], cmd)
	binary.LittleEndian.PutUint16(buf[4:6], sessionID)
	binary.LittleEndian.PutUint16(buf[6:8], replyID)
	copy(buf[8:], data)

	var chk uint32
	i := 0
	for i+1 < len(buf) {
		chk += uint32(binary.LittleEndian.Uint16(buf[i : i+2]))
		i += 2
	}
	if i < len(buf) {
		chk += uint32(buf[i])
	}
	chk = (chk & 0xFFFF) + (chk >> 16)
	chk = (^chk) & 0xFFFF
	binary.LittleEndian.PutUint16(buf[2:4], uint16(chk))

	pkt := make([]byte, 8+len(buf))
	copy(pkt[0:4], []byte{0x50, 0x50, 0x82, 0x7d})
	binary.LittleEndian.PutUint32(pkt[4:8], uint32(len(buf)))
	copy(pkt[8:], buf)
	return pkt
}

func recvZKPacket(conn net.Conn) (uint16, uint16, uint16, []byte, error) {
	hdr := make([]byte, 8)
	if _, err := io.ReadFull(conn, hdr); err != nil {
		return 0, 0, 0, nil, err
	}
	if hdr[0] != 0x50 || hdr[1] != 0x50 || hdr[2] != 0x82 || hdr[3] != 0x7d {
		return 0, 0, 0, nil, fmt.Errorf("invalid ZKTeco packet header")
	}
	length := binary.LittleEndian.Uint32(hdr[4:8])
	if length < 8 || length > 16*1024*1024 {
		return 0, 0, 0, nil, fmt.Errorf("invalid ZKTeco packet length: %d", length)
	}
	data := make([]byte, length)
	if _, err := io.ReadFull(conn, data); err != nil {
		return 0, 0, 0, nil, err
	}
	cmd := binary.LittleEndian.Uint16(data[0:2])
	sess := binary.LittleEndian.Uint16(data[4:6])
	rep := binary.LittleEndian.Uint16(data[6:8])
	return cmd, sess, rep, data[8:], nil
}

func decodeZKTime(val uint32) (time.Time, bool) {
	if val == 0 {
		return time.Time{}, false
	}
	v := val
	sec := int(v % 60)
	v /= 60
	minute := int(v % 60)
	v /= 60
	hour := int(v % 24)
	v /= 24
	day := int(v%31) + 1
	v /= 31
	month := int(v%12) + 1
	v /= 12
	year := int(v) + 2000
	if month < 1 || month > 12 || day < 1 || day > 31 {
		return time.Time{}, false
	}
	return time.Date(year, time.Month(month), day, hour, minute, sec, 0, time.Local), true
}

func zkConnect(ip string, port int, commkey uint32, timeout time.Duration) (net.Conn, uint16, uint16, error) {
	addr := net.JoinHostPort(ip, strconv.Itoa(port))
	conn, err := net.DialTimeout("tcp", addr, timeout)
	if err != nil {
		return nil, 0, 0, err
	}
	_ = conn.SetDeadline(time.Now().Add(timeout))
	if _, err := conn.Write(createZKPacket(1000, 0, 0, nil)); err != nil {
		_ = conn.Close()
		return nil, 0, 0, err
	}
	cmd, sess, rep, _, err := recvZKPacket(conn)
	if err != nil {
		_ = conn.Close()
		return nil, 0, 0, err
	}
	if cmd == 2005 {
		rep++
		key := makeCommKey(commkey, sess, 50)
		if _, err := conn.Write(createZKPacket(1102, sess, rep, key[:])); err != nil {
			_ = conn.Close()
			return nil, 0, 0, err
		}
		cmd, sess, rep, _, err = recvZKPacket(conn)
		if err != nil {
			_ = conn.Close()
			return nil, 0, 0, err
		}
	}
	if cmd != 2000 {
		_ = conn.Close()
		return nil, 0, 0, fmt.Errorf("auth failed on %s (code %d)", addr, cmd)
	}
	return conn, sess, rep, nil
}

func testZKDevice(ip string, port int, commkey uint32) error {
	conn, sess, rep, err := zkConnect(ip, port, commkey, 4*time.Second)
	if err != nil {
		return err
	}
	_, _ = conn.Write(createZKPacket(1001, sess, rep+1, nil))
	_ = conn.Close()
	return nil
}

type SyncResult struct {
	OK        bool     `json:"ok"`
	PgNew     int      `json:"pg_new"`
	PgEmps    int      `json:"pg_emps"`
	ZKChecked int      `json:"zk_checked"`
	ZKOnline  int      `json:"zk_online"`
	Errors    []string `json:"errors,omitempty"`
}

func syncAllSources(cfg AppConfig, sqliteDB *sql.DB) SyncResult {
	res := SyncResult{OK: true}
	if emps, newTx, err := syncFromEasyTimeDB(cfg, sqliteDB); err != nil {
		res.Errors = append(res.Errors, "PG: "+err.Error())
	} else {
		res.PgEmps = emps
		res.PgNew = newTx
	}
	for _, d := range loadDevices(sqliteDB) {
		res.ZKChecked++
		if err := testZKDevice(d.IP, cfg.ZkPort, uint32(cfg.ZkCommkey)); err != nil {
			res.Errors = append(res.Errors, fmt.Sprintf("ZK %s (%s): %v", d.SN, d.IP, err))
		} else {
			res.ZKOnline++
		}
	}
	return res
}
