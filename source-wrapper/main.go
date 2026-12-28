package main

import (
	"archive/zip"
	"bytes"
	_ "embed"
	"flag"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
)

//go:embed source.zip
var sourceZipBytes []byte

const targetRel = "target\\release\\attendance_register.exe"

func extractSource(dest string) error {
	if dest == "" {
		exe, _ := os.Executable()
		dest = filepath.Join(filepath.Dir(exe), "extracted_source")
	}
	if err := os.MkdirAll(dest, 0o755); err != nil {
		return err
	}
	r, err := zip.NewReader(bytes.NewReader(sourceZipBytes), int64(len(sourceZipBytes)))
	if err != nil {
		return err
	}
	for _, f := range r.File {
		target := filepath.Join(dest, filepath.FromSlash(f.Name))
		if !strings.HasPrefix(filepath.Clean(target), filepath.Clean(dest)+string(os.PathSeparator)) && filepath.Clean(target) != filepath.Clean(dest) {
			continue
		}
		if f.FileInfo().IsDir() {
			_ = os.MkdirAll(target, 0o755)
			continue
		}
		_ = os.MkdirAll(filepath.Dir(target), 0o755)
		rc, err := f.Open()
		if err != nil {
			return err
		}
		out, err := os.Create(target)
		if err != nil {
			_ = rc.Close()
			return err
		}
		_, err = io.Copy(out, rc)
		_ = rc.Close()
		_ = out.Close()
		if err != nil {
			return err
		}
	}
	return nil
}

func main() {
	extractFlag := flag.String("extract-source", "", "Extract embedded full codebase to directory and exit")
	extractDefault := flag.Bool("extract", false, "Extract embedded full codebase to ./extracted_source and exit")
	flag.Parse()

	if *extractDefault || *extractFlag != "" {
		if err := extractSource(*extractFlag); err != nil {
			os.Exit(1)
		}
		os.Exit(0)
	}

	exe, _ := os.Executable()
	root := filepath.Dir(exe)
	target := filepath.Join(root, filepath.FromSlash(targetRel))
	cmd := exec.Command(target, flag.Args()...)
	cmd.Dir = root
	_ = cmd.Start()
}