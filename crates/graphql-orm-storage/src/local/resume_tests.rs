use super::Resume;

#[test]
fn a_key_token_resumes_after_that_key() {
    let resume = Resume::parse(Some("a/b"));
    for key in ["a", "a-b", "a/a", "a/b"] {
        assert!(resume.passed_key(key), "{key}");
    }
    for key in ["a/b-c", "a/b0", "a/c", "b"] {
        assert!(!resume.passed_key(key), "{key}");
    }
    // `a/` holds the position; `a-x/` sorts before it; `a/b/` and later
    // directories follow it.
    assert!(resume.passed_directory("a-x/"));
    for directory in ["a/", "a/b/", "a/c/", "b/"] {
        assert!(!resume.passed_directory(directory), "{directory}");
    }
}

#[test]
fn a_directory_token_resumes_after_that_directory() {
    let resume = Resume::parse(Some("a/b/"));
    // Keys before the directory, and every key below it.
    for key in ["a/a", "a/b-c", "a/b.c", "a/b/x", "a/b/x/y"] {
        assert!(resume.passed_key(key), "{key}");
    }
    // `a/b` itself cannot name a file beside the directory `a/b`, and
    // `a/b0` sorts after every key below `a/b/`.
    for key in ["a/b0", "a/c", "b"] {
        assert!(!resume.passed_key(key), "{key}");
    }
    for directory in ["a/a/", "a/b-c/", "a/b/", "a/b/x/"] {
        assert!(resume.passed_directory(directory), "{directory}");
    }
    for directory in ["a/", "a/b0/", "a/c/", "b/"] {
        assert!(!resume.passed_directory(directory), "{directory}");
    }
    assert!(!Resume::parse(None).passed_key("a"));
    assert!(!Resume::parse(None).passed_directory("a/"));
}
