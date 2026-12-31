A scatter-mode ranked read no longer sleeps on a file lock, which could add 30 s over several 9p clients and could block for as long as another program locked the file.
