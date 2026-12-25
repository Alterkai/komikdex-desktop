<?php
mysqli_report( MYSQLI_REPORT_ERROR | MYSQLI_REPORT_STRICT );
list( $host, $port ) = explode( ':', getenv( 'DB_HOST' ) . ':3306' );
$db   = new mysqli( $host, getenv( 'DB_USER' ), getenv( 'DB_PASSWORD' ), '', (int) $port );
$name = getenv( 'DB_NAME' );
if ( ! preg_match( '/^kdx_test_\d+$/D', $name ) ) {
	exit( 1 );
}
$db->query( 'create' === $argv[1] ? "CREATE DATABASE $name" : "DROP DATABASE IF EXISTS $name" );
