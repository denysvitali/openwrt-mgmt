// Command strip takes the line numbers out of a Go program, in place.
//
// Only stack traces use them, which then still have the names of functions. But
// they make up a sixth of the compressed image, and no flag of Go leaves them out.
//
// They are in a table that is described in runtime/symtab.go and runtime2.go. The
// program stays as large as before, but ends that table with zeros.
package main

import (
	"debug/elf"
	"encoding/binary"
	"errors"
	"fmt"
	"os"
)

// Of Go 1.20 and later, see internal/abi/symtab.go.
const magic = 0xfffffff1

// Where the fields of runtime._func are.
const (
	pcsp      = 16
	pcfile    = 20
	pcln      = 24
	npcdata   = 28
	cuOffset  = 32
	startLine = 36
	pcdata    = 44
)

func main() {
	if len(os.Args) != 2 {
		fmt.Fprintln(os.Stderr, "usage: strip PROGRAM")
		os.Exit(2)
	}
	if err := strip(os.Args[1]); err != nil {
		fmt.Fprintf(os.Stderr, "cannot strip %s: %v\n", os.Args[1], err)
		os.Exit(1)
	}
}

func strip(name string) error {
	file, err := os.OpenFile(name, os.O_RDWR, 0)
	if err != nil {
		return err
	}
	defer file.Close()
	program, err := elf.NewFile(file)
	if err != nil {
		return err
	}
	section := program.Section(".gopclntab")
	if section == nil {
		return errors.New("it has no function table")
	}
	table, err := section.Data()
	if err != nil {
		return err
	}
	if err := clean(table, program.ByteOrder); err != nil {
		return err
	}
	if _, err := file.WriteAt(table, int64(section.Offset)); err != nil {
		return err
	}
	return file.Close()
}

func clean(table []byte, order binary.ByteOrder) error {
	if order.Uint32(table) != magic {
		return errors.New("its function table is of an unknown version")
	}
	// Numbers as large as a pointer: how many functions and files there are, an
	// unused one, and where the parts of the table begin.
	size := int(table[7])
	header := func(i int) int {
		field := table[8+i*size:]
		if size == 4 {
			return int(order.Uint32(field))
		}
		return int(order.Uint64(field))
	}
	functions, units, values, index := header(0), header(4), header(6), header(7)

	// Values that depend on the position in a function, such as the line number or
	// the size of the stack. At 0, there are none.
	old := append([]byte(nil), table[values:index]...)
	kept := []byte{0}
	moved := map[uint32]uint32{0: 0}
	move := func(field []byte) error {
		from := order.Uint32(field)
		if _, ok := moved[from]; !ok {
			length, err := lengthOf(old[from:])
			if err != nil {
				return err
			}
			moved[from] = uint32(len(kept))
			kept = append(kept, old[from:][:length]...)
		}
		order.PutUint32(field, moved[from])
		return nil
	}
	for i := range functions {
		// After the entry point of each function.
		at := order.Uint32(table[index+i*8+4:])
		function := table[index+int(at):]
		if err := move(function[pcsp:]); err != nil {
			return err
		}
		for j := range int(order.Uint32(function[npcdata:])) {
			if err := move(function[pcdata+j*4:]); err != nil {
				return err
			}
		}
		for _, field := range []int{pcfile, pcln, cuOffset, startLine} {
			order.PutUint32(function[field:], 0)
		}
	}
	// The names of files, by compilation unit.
	clear(table[units:index])
	copy(table[values:index], kept)
	return nil
}

// Pairs of numbers, how much the value and the position change, until the value
// does not. The first value may be 0.
func lengthOf(values []byte) (int, error) {
	at := 0
	for first := true; ; first = false {
		change, n := binary.Uvarint(values[at:])
		if n <= 0 {
			break
		}
		at += n
		if change == 0 && !first {
			return at, nil
		}
		if _, n = binary.Uvarint(values[at:]); n <= 0 {
			break
		}
		at += n
	}
	return 0, errors.New("its function table is damaged")
}
