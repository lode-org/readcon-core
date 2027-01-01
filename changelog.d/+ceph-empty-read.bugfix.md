On CephFS, a stream read of a file that another node had just published could return no frames and no error; the reader now asks for the length of the file before it takes an empty read for the end.
