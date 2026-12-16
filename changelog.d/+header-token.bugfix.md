A numeric header token that cannot become a number is the error.
`read_all_frames` returns it inside the first window and no longer
reads a long run of data after that token.
