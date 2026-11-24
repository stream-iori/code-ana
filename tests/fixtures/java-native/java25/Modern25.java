package p;

import module java.base;

public class Modern25 {
    static class Base {
        final String message;

        Base(String message) {
            this.message = message;
        }
    }

    static final class Child extends Base {
        Child(String value) {
            String message = normalize(value);
            super(message);
        }
    }

    static String normalize(String value) {
        return value.strip();
    }

    /** Java 25 版本文档。 */
    public String run(String value) {
        // 构造前调用说明
        return List.of(new Child(value)).getFirst().message;
    }
}
