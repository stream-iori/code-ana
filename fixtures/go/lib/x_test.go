package lib_test
import (
 "testing"
 "example.org/check/lib"
)
func TestOuter(t *testing.T) { lib.Mail{}.Send() }
