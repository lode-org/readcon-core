Threaded and ranked writes to OrangeFS store a file from front to back on one thread, because the Linux client can lose a range that is written out of order.
